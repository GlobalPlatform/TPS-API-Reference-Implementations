/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Lowering: [`crate::ast::Cddl`] to [`crate::ir::Schema`].
//!
//! Lowering is the only part of the pipeline that reads the AST, and it is
//! **semantics-preserving**: it resolves names, merges rule extensions,
//! expands generics, and normalizes away grammatical layering, but it does not
//! change which data items match. Anything that *could* change matching —
//! flattening a spliced group into its parent, determinizing a choice,
//! reordering map entries — is an optimization, and lives elsewhere.
//!
//! Lowering is also **total**. It always produces a schema, recording problems
//! as diagnostics instead of returning an error, because every downstream
//! consumer (an editor's inlay hints, a generator's error report) needs
//! something to point at even for a schema that does not fully resolve. The
//! safe failure shape is [`Node::Choice`] with no arms — the type nothing
//! matches — so an unresolvable construct narrows the language rather than
//! widening it.
//!
//! # Passes
//!
//! | Pass | What it does |
//! |------|--------------|
//! | L1   | Interns identifiers and literals |
//! | L2   | Merges `/=` and `//=` extensions into their base rule |
//! | L3   | Infers whether each rule names a type or a group |
//! | L4   | Monomorphizes generic rules |
//! | L5   | Resolves group inclusions and `&`-enumerations |
//! | L6   | Lowers the RFC 8610 Appendix D prelude alongside the document |
//! | L7   | Normalizes shapes (collapses single-element layers) |
//!
//! L1, L6, and L7 are not separate traversals: interning, prelude inclusion,
//! and shape collapsing all happen as the tree is walked, because deferring
//! them would mean building nodes only to immediately rewrite them.
//!
//! See `CDDL_IR_DESIGN.md` §8.

use std::collections::HashMap;

use crate::ast::{
    self, Assignment, Cddl, Constraint, ConstraintOp, GenericArg, GrpChoice, GrpEnt, GrpEntBody,
    HeadNumber, MemberKey, Span, Type, Type1, Type2, Value,
};
use crate::error::{Diagnostic, Level};
use crate::ir::node::{
    ChoiceId, CtlOp, Entry, EntryBody, Group, GroupChoice, GroupId, HeadSel, Key, Kind, Lit, LitId,
    Node, NodeId, Occur, Origin, ProvId, RuleBody, RuleDef, RuleId, Symbol,
};
use crate::ir::prov::Pass;
use crate::ir::{Facts, Schema};
use crate::validator::prelude_ast;

// ─── Options ──────────────────────────────────────────────────────────────────

/// Limits and switches for lowering.
///
/// The instantiation limits are not tuning knobs, they are a soundness
/// requirement. RFC 8610 §3.10 defines generics by substitution and says
/// nothing about termination, so `a<t> = [a<[t]>]` is a well-formed document
/// that expands without bound. Until that is specified (`CDDL_IR_DESIGN.md`
/// §12 S8), a compiler has to impose its own bound and say so in a diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerOptions {
    /// Maximum number of distinct generic instantiations to create.
    pub max_instantiations: usize,
    /// Maximum nesting depth of generic instantiation.
    pub max_instantiation_depth: u32,
    /// Whether to lower the RFC 8610 Appendix D prelude into the schema.
    ///
    /// Off only for tests that want to inspect a document's rules without the
    /// prelude's; a real compilation always needs it, because the prelude is
    /// where `uint`, `tstr`, and the tag types are actually defined.
    pub include_prelude: bool,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            max_instantiations: 1024,
            max_instantiation_depth: 16,
            include_prelude: true,
        }
    }
}

/// The result of lowering.
#[derive(Debug, Clone)]
pub struct LowerResult {
    /// The schema, always produced.
    pub schema: Schema,
    /// Problems found while lowering, in no particular order.
    pub diagnostics: Vec<Diagnostic>,
}

impl LowerResult {
    /// Whether any diagnostic is an error.
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.level == Level::Error)
    }
}

/// Lower `cddl` with default options.
pub fn lower(cddl: &Cddl) -> LowerResult {
    lower_with_options(cddl, &LowerOptions::default())
}

/// Lower `cddl` with explicit options.
pub fn lower_with_options(cddl: &Cddl, opts: &LowerOptions) -> LowerResult {
    let mut lw = Lowerer::new(opts.clone());
    lw.run(cddl);
    LowerResult {
        schema: lw.schema,
        diagnostics: lw.diagnostics,
    }
}

// ─── Reserved handles ─────────────────────────────────────────────────────────

/// The node that nothing matches, reserved as node 0 of every schema.
///
/// Having a valid "matches nothing" handle available before any lowering
/// happens is what lets every error path narrow the language instead of
/// widening it. A rule whose body could not be lowered points here, so a
/// generator built from a broken schema rejects data rather than accepting it.
const NOTHING: NodeId = NodeId(0);

/// The group that nothing matches, reserved as group 0 of every schema.
const NOTHING_GROUP: GroupId = GroupId(0);

// ─── Pending rules ────────────────────────────────────────────────────────────

/// A rule's AST contributions, gathered by pass L2 before anything is lowered.
///
/// A CDDL name can be defined once with `=` and then extended any number of
/// times with `/=` or `//=` (RFC 8610 §2.2.2), so the unit of lowering is a
/// *name* and all of its contributions, not an individual `ast::Rule`.
struct Pending<'a> {
    /// The rule name.
    name: &'a str,
    /// Its interned form.
    sym: Symbol,
    /// Generic parameter names, from the `=` definition.
    params: Vec<&'a str>,
    /// Where the definition came from.
    origin: Origin,
    /// The inferred kind, filled in by L3.
    kind: Kind,
    /// The `=` definition, if there is one. A socket may have only extensions.
    base: Option<&'a ast::Rule>,
    /// `/=` contributions, in document order.
    type_ext: Vec<&'a ast::Rule>,
    /// `//=` contributions, in document order.
    group_ext: Vec<&'a ast::Rule>,
    /// Span to blame for the rule as a whole.
    span: Span,
}

impl<'a> Pending<'a> {
    /// Whether this name has any definition at all, as opposed to being an
    /// implicitly created socket.
    fn is_defined(&self) -> bool {
        self.base.is_some() || !self.type_ext.is_empty() || !self.group_ext.is_empty()
    }
}

// ─── Lowerer ──────────────────────────────────────────────────────────────────

pub(super) struct Lowerer<'a> {
    opts: LowerOptions,
    schema: Schema,
    diagnostics: Vec<Diagnostic>,
    /// One entry per [`RuleId`], parallel to the schema's rule table.
    pending: Vec<Pending<'a>>,
    /// Name to [`RuleId`].
    index: HashMap<&'a str, RuleId>,
    /// Generic parameters of the rule currently being lowered.
    params: Vec<&'a str>,
    /// Whether the rule currently being lowered came from the prelude, which
    /// decides whether spans point into the document or into the prelude text,
    /// and suppresses diagnostics the user cannot act on.
    in_prelude: bool,
    /// Memo for pass L4, keyed by template and argument handles.
    mono: HashMap<(RuleId, Vec<NodeId>), RuleId>,
    /// How many instantiations L4 has created.
    instantiations: usize,
    /// Set once an instantiation limit has been reported, so one runaway
    /// generic produces one diagnostic rather than hundreds.
    limit_reported: bool,
}

impl<'a> Lowerer<'a> {
    fn new(opts: LowerOptions) -> Self {
        let mut schema = Schema::new();
        let nothing = schema.push_node(Node::Choice { arms: Box::new([]) });
        debug_assert_eq!(nothing, NOTHING);
        let nothing_group = schema.push_group(Group::nothing());
        debug_assert_eq!(nothing_group, NOTHING_GROUP);
        Self {
            opts,
            schema,
            diagnostics: Vec::new(),
            pending: Vec::new(),
            index: HashMap::new(),
            params: Vec::new(),
            in_prelude: false,
            mono: HashMap::new(),
            instantiations: 0,
            limit_reported: false,
        }
    }

    fn run(&mut self, cddl: &'a Cddl) {
        self.collect(cddl);
        self.infer_kinds();
        self.check_after("kind inference");
        self.lower_bodies();
        self.check_after("body lowering");
        self.monomorphize();
        self.check_after("monomorphization");
        self.splice_groups();
        self.check_after("group splicing");
        self.resolve_enums();
        self.set_root(cddl);
        let facts = super::analyse::compute(&self.schema);
        self.schema.set_facts(facts);
    }

    /// Assert that the schema still holds together, in debug builds only.
    ///
    /// Every pass here rewrites an arena in place, and a pass that leaves a
    /// handle pointing at something it replaced produces a schema that is
    /// usable and wrong. Checking between passes is what attributes such a
    /// break to the pass that caused it rather than to whichever consumer
    /// eventually trips over it.
    ///
    /// [`Strictness::Handles`] rather than `Lowered`, because lowering's own
    /// scaffolding is still present by design at each of these points.
    fn check_after(&self, pass: &str) {
        if cfg!(debug_assertions) {
            let violations = self.schema.validate(super::validate::Strictness::Handles);
            assert!(
                violations.is_empty(),
                "pass `{pass}` left the schema inconsistent:\n  {}",
                violations
                    .iter()
                    .map(super::validate::Violation::to_string)
                    .collect::<Vec<_>>()
                    .join("\n  ")
            );
        }
    }

    // ── Diagnostics ───────────────────────────────────────────────────────────

    fn error(&mut self, span: &Span, message: impl Into<String>) {
        // A diagnostic about prelude text has no location the user can act on,
        // and the prelude is this crate's own source, so a problem there is a
        // defect to fix rather than something to report at every compilation.
        if self.in_prelude {
            debug_assert!(false, "prelude lowering produced a diagnostic");
            return;
        }
        self.diagnostics.push(Diagnostic {
            level: Level::Error,
            span: span.clone(),
            message: message.into(),
        });
    }

    fn warning(&mut self, span: &Span, message: impl Into<String>) {
        if self.in_prelude {
            return;
        }
        self.diagnostics.push(Diagnostic {
            level: Level::Warning,
            span: span.clone(),
            message: message.into(),
        });
    }

    fn prov(&mut self, span: &Span) -> ProvId {
        if self.in_prelude {
            self.schema.record_prelude(span)
        } else {
            self.schema.record_source(span)
        }
    }

    // ── L1/L2/L6: collect contributions ───────────────────────────────────────

    /// Gather every name's contributions, prelude first so that a document can
    /// extend a prelude rule with `/=` and replace one with `=`.
    fn collect(&mut self, cddl: &'a Cddl) {
        if self.opts.include_prelude {
            for rule in &prelude_ast().rules {
                self.add_contribution(rule, Origin::Prelude);
            }
        }
        for rule in &cddl.rules {
            self.add_contribution(rule, Origin::Document);
        }
    }

    fn add_contribution(&mut self, rule: &'a ast::Rule, origin: Origin) {
        let id = match self.index.get(rule.name.as_str()) {
            Some(&id) => id,
            None => {
                let sym = self.schema.intern_symbol(&rule.name);
                let id = RuleId(self.pending.len() as u32);
                self.pending.push(Pending {
                    name: &rule.name,
                    sym,
                    params: Vec::new(),
                    origin,
                    kind: Kind::Unknown,
                    base: None,
                    type_ext: Vec::new(),
                    group_ext: Vec::new(),
                    span: rule.span.clone(),
                });
                self.index.insert(&rule.name, id);
                id
            }
        };
        let slot = &mut self.pending[id.0 as usize];
        match rule.assignment {
            Assignment::Assign => {
                // A document `=` replaces a prelude definition outright rather
                // than extending it: RFC 8610 Appendix D makes the prelude
                // available, and a document that redefines `int` means its own
                // `int`. A `=` after a document `=` is a duplicate definition,
                // which the validator reports; here the first definition wins
                // so that references already resolved are not recaptured.
                if slot.origin == Origin::Prelude && origin == Origin::Document {
                    slot.origin = Origin::Document;
                    slot.base = None;
                    slot.type_ext.clear();
                    slot.group_ext.clear();
                    slot.span = rule.span.clone();
                }
                if slot.base.is_none() {
                    slot.base = Some(rule);
                    slot.params = rule
                        .generic_parm
                        .as_ref()
                        .map(|p| p.params.iter().map(String::as_str).collect())
                        .unwrap_or_default();
                    slot.span = rule.span.clone();
                }
            }
            Assignment::TypeExtend => slot.type_ext.push(rule),
            Assignment::GroupExtend => slot.group_ext.push(rule),
        }
    }

    /// Create a rule for a referenced but undefined name, so that references
    /// are uniform.
    ///
    /// RFC 8610 §3.9 makes an unplugged socket legal and states that with no
    /// definition "there is no way to match the socket", so the created rule's
    /// body is the empty choice or empty group. The `$`/`$$` sigil decides
    /// which, following §3.9's convention of `$` for type sockets and `$$` for
    /// group sockets — the only signal available when there is no definition to
    /// infer from.
    fn declare_socket(&mut self, name: &'a str) -> RuleId {
        if let Some(&id) = self.index.get(name) {
            return id;
        }
        let sym = self.schema.intern_symbol(name);
        let id = RuleId(self.pending.len() as u32);
        let kind = if name.starts_with("$$") {
            Kind::Group
        } else {
            Kind::Type
        };
        self.pending.push(Pending {
            name,
            sym,
            params: Vec::new(),
            origin: Origin::Document,
            kind,
            base: None,
            type_ext: Vec::new(),
            group_ext: Vec::new(),
            span: Span::new(0, 0),
        });
        self.index.insert(name, id);
        id
    }

    // ── L3: kind inference ────────────────────────────────────────────────────

    /// Decide for each rule whether it names a type or a group.
    ///
    /// RFC 8610 Appendix C states the problem — "whether a name is a type or a
    /// group name isn't always determined by syntax alone", and deciding it
    /// "may need to span several levels of rule definitions" — but specifies no
    /// algorithm. This computes a least fixpoint over alias edges: a rule whose
    /// body is a bare reference inherits its target's kind, and everything else
    /// is decided locally.
    ///
    /// Names still undecided after the fixpoint are typed, because the grammar
    /// itself is biased that way: `rule` tries the `assignt`/`type` branch
    /// before the `assigng`/`grpent` one, so a right-hand side that parses as
    /// both is a type. What remains undecided is an alias cycle (`a = b`,
    /// `b = a`) or an alias into an unresolved name, neither of which can match
    /// any data item regardless of how it is classified.
    fn infer_kinds(&mut self) {
        // Seed.
        let mut alias: Vec<Option<&'a str>> = vec![None; self.pending.len()];
        for (p, slot) in self.pending.iter_mut().zip(&mut alias) {
            if p.kind != Kind::Unknown {
                continue; // already decided (implicit socket)
            }
            if !p.group_ext.is_empty() {
                p.kind = Kind::Group;
                continue;
            }
            let decided = match p.base.map(|r| &r.body) {
                Some(ast::RuleBody::Group(_)) => Some(Kind::Group),
                Some(ast::RuleBody::Type(t)) => match alias_target(t, 0) {
                    // A bare alias defers to its target, unless the target is
                    // one of this rule's own generic parameters, which is a
                    // type by construction.
                    Some(target) if !p.params.contains(&target) => {
                        *slot = Some(target);
                        None
                    }
                    _ => Some(Kind::Type),
                },
                None if !p.type_ext.is_empty() => Some(Kind::Type),
                None => None,
            };
            if let Some(kind) = decided {
                p.kind = kind;
            }
        }

        // Fixpoint over alias edges. Each round decides at least one rule or
        // stops, so `pending.len()` rounds suffice.
        for _ in 0..self.pending.len() {
            let mut changed = false;
            for (i, &edge) in alias.iter().enumerate() {
                if self.pending[i].kind != Kind::Unknown {
                    continue;
                }
                let Some(target) = edge else { continue };
                let target_kind = self
                    .index
                    .get(target)
                    .map(|&id| self.pending[id.0 as usize].kind)
                    .unwrap_or(Kind::Unknown);
                if target_kind != Kind::Unknown {
                    self.pending[i].kind = target_kind;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        for p in &mut self.pending {
            if p.kind == Kind::Unknown {
                p.kind = Kind::Type;
            }
        }
    }

    fn kind_of(&self, name: &str) -> Option<Kind> {
        self.index
            .get(name)
            .map(|&id| self.pending[id.0 as usize].kind)
    }

    // ── Rule bodies ───────────────────────────────────────────────────────────

    /// Create every rule, then lower every body.
    ///
    /// Rules are created first, with placeholder bodies pointing at
    /// [`NOTHING`], so that a reference to a rule defined later in the document
    /// resolves to a real [`RuleId`] on first sight. Lowering bodies can then
    /// append rules of its own — implicit sockets — without disturbing any
    /// handle already issued.
    fn lower_bodies(&mut self) {
        for i in 0..self.pending.len() {
            let p = &self.pending[i];
            let rule = RuleDef {
                name: p.sym,
                kind: p.kind,
                params: Box::new([]),
                body: RuleBody::Type(NOTHING),
                origin: p.origin,
                prov: ProvId(0),
            };
            let id = self.schema.push_rule(rule);
            debug_assert_eq!(id, RuleId(i as u32));
        }

        let mut i = 0;
        while i < self.pending.len() {
            self.lower_rule(RuleId(i as u32));
            i += 1;
            // `lower_rule` may have declared implicit sockets, which need rule
            // records of their own; they have no bodies to lower.
            while self.schema.rule_count() < self.pending.len() {
                let p = &self.pending[self.schema.rule_count()];
                let (kind, sym, origin) = (p.kind, p.sym, p.origin);
                let body = match kind {
                    Kind::Group => RuleBody::Group(NOTHING_GROUP),
                    _ => RuleBody::Type(NOTHING),
                };
                self.schema.push_rule(RuleDef {
                    name: sym,
                    kind,
                    params: Box::new([]),
                    body,
                    origin,
                    prov: ProvId(0),
                });
            }
        }
    }

    fn lower_rule(&mut self, id: RuleId) {
        let idx = id.0 as usize;
        let (base, type_ext, group_ext, params, kind, origin, span) = {
            let p = &self.pending[idx];
            (
                p.base,
                p.type_ext.clone(),
                p.group_ext.clone(),
                p.params.clone(),
                p.kind,
                p.origin,
                p.span.clone(),
            )
        };
        if !self.pending[idx].is_defined() {
            return; // implicit socket: body already matches nothing
        }

        self.in_prelude = origin == Origin::Prelude;
        self.params = params.clone();
        let prov = self.prov(&span);

        let body = if kind == Kind::Group {
            let mut choices: Vec<ChoiceId> = Vec::new();
            if let Some(rule) = base {
                match &rule.body {
                    ast::RuleBody::Group(ent) => {
                        let e = self.lower_entry(ent);
                        choices.push(self.schema.push_choice(GroupChoice {
                            entries: Box::new([e]),
                        }));
                    }
                    // A group rule whose `=` body parsed as a type: the only
                    // way this happens is an alias (`a = b` with `b` a group),
                    // so the target's choices are this rule's choices. Pass L5
                    // resolves it, via a single-entry inclusion.
                    ast::RuleBody::Type(t) => {
                        if let Some(target) = alias_target(t, 0) {
                            let rule_id = self.resolve_rule(target, &t.span);
                            let e = Entry {
                                occur: Occur::EXACTLY_ONCE,
                                key: Key::None,
                                body: EntryBody::Include {
                                    rule: rule_id,
                                    args: Box::new([]),
                                    unwrap: false,
                                },
                                cut: false,
                                prov,
                            };
                            choices.push(self.schema.push_choice(GroupChoice {
                                entries: Box::new([e]),
                            }));
                        } else {
                            let node = self.lower_type(t);
                            let e = Entry {
                                occur: Occur::EXACTLY_ONCE,
                                key: Key::None,
                                body: EntryBody::Value(node),
                                cut: false,
                                prov,
                            };
                            choices.push(self.schema.push_choice(GroupChoice {
                                entries: Box::new([e]),
                            }));
                        }
                    }
                }
            }
            // RFC 8610 §3.9: each `//=` plug contributes one more group choice.
            for rule in &group_ext {
                match &rule.body {
                    ast::RuleBody::Group(ent) => {
                        let e = self.lower_entry(ent);
                        choices.push(self.schema.push_choice(GroupChoice {
                            entries: Box::new([e]),
                        }));
                    }
                    ast::RuleBody::Type(t) => {
                        let node = self.lower_type(t);
                        let e = Entry {
                            occur: Occur::EXACTLY_ONCE,
                            key: Key::None,
                            body: EntryBody::Value(node),
                            cut: false,
                            prov,
                        };
                        choices.push(self.schema.push_choice(GroupChoice {
                            entries: Box::new([e]),
                        }));
                    }
                }
            }
            RuleBody::Group(self.schema.push_group(Group {
                choices: choices.into_boxed_slice(),
            }))
        } else {
            // RFC 8610 §2.2.2: `/=` appends type choices to the base.
            let mut arms: Vec<NodeId> = Vec::new();
            if let Some(rule) = base {
                match &rule.body {
                    ast::RuleBody::Type(t) => arms.extend(self.lower_type_arms(t)),
                    ast::RuleBody::Group(ent) => {
                        // Grammatically a group rule but classified as a type:
                        // an alias chain decided it. Lower the entry's value.
                        let e = self.lower_entry(ent);
                        match e.body {
                            EntryBody::Value(n) => arms.push(n),
                            _ => arms.push(NOTHING),
                        }
                    }
                }
            }
            for rule in &type_ext {
                match &rule.body {
                    ast::RuleBody::Type(t) => arms.extend(self.lower_type_arms(t)),
                    ast::RuleBody::Group(_) => {
                        self.error(
                            &rule.span,
                            format!(
                                "`{}` is a type but is extended with a group choice",
                                self.pending[idx].name
                            ),
                        );
                    }
                }
            }
            RuleBody::Type(self.collapse_arms(arms))
        };

        let param_syms: Vec<Symbol> = params
            .iter()
            .map(|p| self.schema.intern_symbol(p))
            .collect();
        self.schema.set_rule_body(id, body);
        self.schema
            .set_rule_params(id, param_syms.into_boxed_slice());
        self.schema.set_rule_prov(id, prov);

        self.params.clear();
        self.in_prelude = false;
    }

    /// Lower a `type` as a list of choice arms, so that a caller merging
    /// several `type`s (a base plus its `/=` extensions) gets one flat choice
    /// rather than a choice of choices.
    fn lower_type_arms(&mut self, t: &'a Type) -> Vec<NodeId> {
        t.choices.iter().map(|t1| self.lower_type1(t1)).collect()
    }

    /// L7: a one-arm choice is that arm; a no-arm choice is [`NOTHING`].
    fn collapse_arms(&mut self, mut arms: Vec<NodeId>) -> NodeId {
        match arms.len() {
            0 => NOTHING,
            1 => arms.pop().expect("length checked"),
            _ => self.schema.push_node(Node::Choice {
                arms: arms.into_boxed_slice(),
            }),
        }
    }

    // ── Type lowering ─────────────────────────────────────────────────────────

    fn lower_type(&mut self, t: &'a Type) -> NodeId {
        let arms = self.lower_type_arms(t);
        self.collapse_arms(arms)
    }

    fn lower_type1(&mut self, t: &'a Type1) -> NodeId {
        let base = self.lower_type2(&t.base);
        match &t.constraint {
            None => base,
            Some(c) => self.lower_constraint(base, c, &t.span),
        }
    }

    fn lower_constraint(&mut self, base: NodeId, c: &'a Constraint, span: &Span) -> NodeId {
        let rhs = self.lower_type2(&c.target);
        match &c.op {
            ConstraintOp::RangeInclusive | ConstraintOp::RangeExclusive => {
                let inclusive = matches!(c.op, ConstraintOp::RangeInclusive);
                self.schema.push_node(Node::Range {
                    lo: base,
                    hi: rhs,
                    inclusive,
                })
            }
            ConstraintOp::Control(name) => {
                let sym = self.schema.intern_symbol(name);
                let op = CtlOp::from_name(name, sym);
                if matches!(op, CtlOp::Other(_)) {
                    // Not an error: RFC 8610 §6.1 makes the operator set
                    // extensible through IANA, so an unknown operator may be a
                    // perfectly valid one this build does not implement. It is
                    // recorded with class `Unknown` so that a consumer can
                    // refuse to generate code for it rather than silently
                    // ignoring the constraint.
                    self.warning(
                        span,
                        format!("control operator `.{name}` is not known to this build"),
                    );
                }
                self.schema.push_node(Node::Control {
                    op,
                    target: base,
                    controller: rhs,
                })
            }
        }
    }

    fn lower_type2(&mut self, t: &'a Type2) -> NodeId {
        match t {
            Type2::Value(v) => {
                let lit = self.lower_value(v);
                self.schema.push_node(Node::Lit(lit))
            }
            Type2::Any(_) => self.schema.push_node(Node::Any),
            // L7: parentheses exist to override precedence and carry no
            // meaning of their own, so the wrapper is dropped.
            Type2::ParenType(inner) => self.lower_type(inner),
            Type2::Typename { name, args, span } => self.lower_typename(name, args.as_ref(), span),
            Type2::Map(g) => {
                let group = self.lower_group(g);
                self.schema.push_node(Node::Map(group))
            }
            Type2::Array(g) => {
                let group = self.lower_group(g);
                self.schema.push_node(Node::Array(group))
            }
            Type2::EnumGroup(g) => {
                let group = self.lower_group(g);
                self.schema.push_node(Node::Enum(group))
            }
            Type2::EnumRef { name, args, span } => {
                // `& groupname` becomes an enumeration over a group holding a
                // single inclusion, so that pass L5's splicing does the name
                // resolution and no second mechanism is needed.
                let rule = self.resolve_rule(name, span);
                let arg_nodes = self.lower_generic_args(args.as_ref());
                let prov = self.prov(span);
                let entry = Entry {
                    occur: Occur::EXACTLY_ONCE,
                    key: Key::None,
                    body: EntryBody::Include {
                        rule,
                        args: arg_nodes,
                        unwrap: false,
                    },
                    cut: false,
                    prov,
                };
                let choice = self.schema.push_choice(GroupChoice {
                    entries: Box::new([entry]),
                });
                let group = self.schema.push_group(Group {
                    choices: Box::new([choice]),
                });
                self.schema.push_node(Node::Enum(group))
            }
            Type2::Unwrap { name, args, span } => {
                let rule = self.resolve_rule(name, span);
                let arg_nodes = self.lower_generic_args(args.as_ref());
                self.schema.push_node(Node::Unwrap {
                    rule,
                    args: arg_nodes,
                })
            }
            Type2::Tagged { tag, inner, span } => {
                let number = self.lower_head(tag.as_ref(), span);
                let inner = self.lower_type(inner);
                self.schema.push_node(Node::Tag { number, inner })
            }
            Type2::MajorType { major, ai, span } => {
                let sel = self.lower_head(ai.as_ref(), span);
                if *major == 6 {
                    // L7: `#6.N` and `#6.N(any)` are the same type, so there is
                    // one node shape for a tag rather than two.
                    let inner = self.schema.push_node(Node::Any);
                    self.schema.push_node(Node::Tag { number: sel, inner })
                } else {
                    self.schema.push_node(Node::Major {
                        major: *major,
                        ai: sel,
                    })
                }
            }
        }
    }

    fn lower_typename(
        &mut self,
        name: &'a str,
        args: Option<&'a GenericArg>,
        span: &Span,
    ) -> NodeId {
        // A generic parameter shadows any rule of the same name, because
        // substitution happens before name resolution (RFC 8610 §3.10).
        if let Some(pos) = self.params.iter().position(|p| *p == name) {
            if args.is_some() {
                self.error(
                    span,
                    format!("generic parameter `{name}` cannot take generic arguments"),
                );
            }
            return self.schema.push_node(Node::Param(pos as u16));
        }
        let rule = self.resolve_rule(name, span);
        match args {
            None => self.schema.push_node(Node::Ref(rule)),
            Some(_) => {
                let arg_nodes = self.lower_generic_args(args);
                self.schema.push_node(Node::Inst {
                    rule,
                    args: arg_nodes,
                })
            }
        }
    }

    fn lower_generic_args(&mut self, args: Option<&'a GenericArg>) -> Box<[NodeId]> {
        match args {
            None => Box::new([]),
            Some(a) => a
                .args
                .iter()
                .map(|t1| self.lower_type1(t1))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }
    }

    /// Resolve `name` to a rule, declaring an implicit socket if it is not
    /// defined anywhere.
    fn resolve_rule(&mut self, name: &'a str, span: &Span) -> RuleId {
        if let Some(&id) = self.index.get(name) {
            return id;
        }
        if !name.starts_with('$') {
            // RFC 8610 §3.9 exempts sockets from this; everything else is a
            // genuine dangling reference.
            self.error(span, format!("undefined name `{name}`"));
        }
        self.declare_socket(name)
    }

    fn lower_value(&mut self, v: &Value) -> LitId {
        match v {
            Value::Int(i) => self.schema.intern_lit(Lit::Int(*i)),
            Value::Float(f) => self.schema.intern_lit(Lit::Float(f.to_bits())),
            Value::Text(s) => self.schema.intern_text(s),
            Value::Bytes(b) => self.schema.intern_bytes(&b.bytes),
        }
    }

    /// Lower a tag number or additional-information value.
    fn lower_head(&mut self, hn: Option<&'a HeadNumber>, _span: &Span) -> HeadSel {
        match hn {
            None => HeadSel::Absent,
            Some(HeadNumber::Literal(n)) => HeadSel::Exact(*n),
            Some(HeadNumber::Type(t)) => match enumerate_head(t) {
                Some(sel) => sel,
                // RFC 9682 §3.2 allows any type here. One that cannot be
                // enumerated statically defeats tag dispatch, which is what
                // `CDDL_IR_DESIGN.md` §12 S5 asks the WG about. A name that
                // resolves to a literal is left `Dynamic` for now and promoted
                // by constant folding, once references have been resolved.
                None => HeadSel::Dynamic(self.lower_type(t)),
            },
        }
    }

    // ── Group lowering ────────────────────────────────────────────────────────

    fn lower_group(&mut self, g: &'a ast::Group) -> GroupId {
        // The parser yields zero choices for an entry with no body at all,
        // which is the empty group `()`: it matches the empty sequence, so it
        // is one choice with no entries, not zero choices.
        if g.choices.is_empty() {
            let choice = self.schema.push_choice(GroupChoice {
                entries: Box::new([]),
            });
            return self.schema.push_group(Group {
                choices: Box::new([choice]),
            });
        }
        let choices: Vec<ChoiceId> = g.choices.iter().map(|c| self.lower_grp_choice(c)).collect();
        self.schema.push_group(Group {
            choices: choices.into_boxed_slice(),
        })
    }

    fn lower_grp_choice(&mut self, c: &'a GrpChoice) -> ChoiceId {
        let entries: Vec<Entry> = c.entries.iter().map(|e| self.lower_entry(e)).collect();
        self.schema.push_choice(GroupChoice {
            entries: entries.into_boxed_slice(),
        })
    }

    fn lower_entry(&mut self, e: &'a GrpEnt) -> Entry {
        let prov = self.prov(&e.span);
        let occur = lower_occur(e.occur.as_ref());
        if !occur.is_satisfiable() {
            self.warning(
                &e.span,
                "occurrence indicator has an upper bound below its lower bound, so this entry can never match",
            );
        }
        let (key, cut) = self.lower_member_key(e.key.as_ref());
        let body = self.lower_entry_body(e);
        Entry {
            occur,
            key,
            body,
            cut,
            prov,
        }
    }

    fn lower_entry_body(&mut self, e: &'a GrpEnt) -> EntryBody {
        match &e.entry {
            GrpEntBody::GroupRef { name, args, span } => {
                let rule = self.resolve_rule(name, span);
                let args = self.lower_generic_args(args.as_ref());
                EntryBody::Include {
                    rule,
                    args,
                    unwrap: false,
                }
            }
            GrpEntBody::InlineGroup(g) => EntryBody::Group(self.lower_group(g)),
            GrpEntBody::Type(t) => {
                // A keyless entry whose body is a bare name may be a group
                // inclusion rather than a value: the grammar cannot tell them
                // apart, which is exactly the ambiguity RFC 8610 Appendix C
                // describes, and pass L3's kind inference is what resolves it.
                if e.key.is_none() {
                    if let Some(name) = alias_target(t, 0) {
                        if self.kind_of(name) == Some(Kind::Group) {
                            let rule = self.resolve_rule(name, &t.span);
                            return EntryBody::Include {
                                rule,
                                args: Box::new([]),
                                unwrap: false,
                            };
                        }
                    }
                    // `~name` in a keyless entry is an unwrap-and-splice, which
                    // is the position RFC 8610 §3.7 exists for.
                    if let Some((name, args, span)) = unwrap_target(t) {
                        let rule = self.resolve_rule(name, span);
                        let args = self.lower_generic_args(args);
                        return EntryBody::Include {
                            rule,
                            args,
                            unwrap: true,
                        };
                    }
                }
                EntryBody::Value(self.lower_type(t))
            }
        }
    }

    /// Lower a member key, returning it together with whether it cuts.
    ///
    /// RFC 8610 §3.5.4: "the cut operator is implied by the use of the `:`
    /// syntax", so a bareword or literal key always cuts, and a `=>` key cuts
    /// only when `^` is written.
    fn lower_member_key(&mut self, k: Option<&'a MemberKey>) -> (Key, bool) {
        match k {
            None => (Key::None, false),
            Some(MemberKey::Bareword { name, .. }) => {
                let lit = self.schema.intern_text(name);
                (Key::Lit(lit), true)
            }
            Some(MemberKey::Value { key, .. }) => {
                let lit = self.lower_value(key);
                (Key::Lit(lit), true)
            }
            Some(MemberKey::Type { key, cut, .. }) => {
                let node = self.lower_type1(key);
                // A `=>` key that happens to be a literal is still a literal
                // key, and recording it as one is what lets map-key indexing
                // treat `"a" => int` and `a: int` alike.
                let as_lit = match self.schema.node(node) {
                    Some(Node::Lit(lit)) => Some(*lit),
                    _ => None,
                };
                match as_lit {
                    Some(lit) => (Key::Lit(lit), *cut),
                    None => (Key::Type(node), *cut),
                }
            }
        }
    }

    // ── Entry point ───────────────────────────────────────────────────────────

    /// Nominate the document's first rule as the entry point.
    ///
    /// RFC 8610 §3.1: "the first rule defined in a CDDL data model is the one
    /// that the data model is about". A document with no rules has no entry
    /// point, which RFC 9682 §3.1 makes legal.
    /// Nominate the schema's entry point.
    ///
    /// RFC 8610 §3.1 makes "the first rule" the entry point, but does not say
    /// what to do when that rule is a generic template. A template has no
    /// instances — `a<t> = [t]` describes a family of types, not a type — so
    /// nominating it would hand every consumer a root it cannot match, and the
    /// self-check rejects exactly that. The first rule that takes no parameters
    /// is therefore used instead: it is the first rule the author could have
    /// meant as an entry point, which is as close to §3.1's intent as the text
    /// supports.
    ///
    /// A document consisting only of templates has no entry point, which is the
    /// same answer RFC 9682 §3.1 gives for a document with no rules at all.
    fn set_root(&mut self, cddl: &'a Cddl) {
        let root = cddl
            .rules
            .iter()
            .filter_map(|r| self.index.get(r.name.as_str()).copied())
            .find(|&id| {
                self.schema
                    .rule(id)
                    .is_some_and(|r| !crate::ir::RuleDef::is_template(r))
            });
        self.schema.set_root(root);
    }
}

// ─── AST inspection helpers ───────────────────────────────────────────────────

/// If `t` is nothing but a bare reference to a name, that name.
///
/// Used both by kind inference and by group-entry lowering, which need the same
/// question answered: is this type expression *only* a name, such that whatever
/// the name stands for is what this expression means?
fn alias_target(t: &Type, depth: u32) -> Option<&str> {
    const MAX_DEPTH: u32 = 32;
    if depth >= MAX_DEPTH || t.choices.len() != 1 {
        return None;
    }
    let t1 = &t.choices[0];
    if t1.constraint.is_some() {
        return None;
    }
    match &t1.base {
        Type2::Typename {
            name, args: None, ..
        } => Some(name),
        Type2::ParenType(inner) => alias_target(inner, depth + 1),
        _ => None,
    }
}

/// If `t` is nothing but `~name` or `~name<args>`, its parts.
fn unwrap_target(t: &Type) -> Option<(&str, Option<&GenericArg>, &Span)> {
    if t.choices.len() != 1 {
        return None;
    }
    let t1 = &t.choices[0];
    if t1.constraint.is_some() {
        return None;
    }
    match &t1.base {
        Type2::Unwrap { name, args, span } => Some((name, args.as_ref(), span)),
        _ => None,
    }
}

fn lower_occur(o: Option<&ast::Occur>) -> Occur {
    match o {
        None => Occur::EXACTLY_ONCE,
        Some(ast::Occur::Optional) => Occur::OPTIONAL,
        Some(ast::Occur::OneOrMore) => Occur::ONE_OR_MORE,
        Some(ast::Occur::Bounded { lower, upper }) => Occur {
            lo: lower.unwrap_or(0),
            hi: *upper,
        },
    }
}

/// Try to enumerate a non-literal head number statically.
///
/// Succeeds for the shapes RFC 9277's tag ranges actually use — a literal, a
/// range of literals, or a choice of those — and fails for anything needing
/// name resolution, which is left to constant folding.
fn enumerate_head(t: &Type) -> Option<HeadSel> {
    let mut parts: Vec<HeadSel> = Vec::with_capacity(t.choices.len());
    for t1 in &t.choices {
        parts.push(enumerate_head1(t1)?);
    }
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(HeadSel::Set(parts.into_boxed_slice())),
    }
}

fn enumerate_head1(t1: &Type1) -> Option<HeadSel> {
    let lo = literal_uint(&t1.base)?;
    match &t1.constraint {
        None => Some(HeadSel::Exact(lo)),
        Some(c) => {
            let hi = literal_uint(&c.target)?;
            match c.op {
                ConstraintOp::RangeInclusive => Some(HeadSel::Range(lo, hi)),
                // An exclusive range with an upper bound of zero is empty, and
                // `HeadSel` has no empty case, so it is not enumerable here.
                ConstraintOp::RangeExclusive if hi > 0 => Some(HeadSel::Range(lo, hi - 1)),
                _ => None,
            }
        }
    }
}

fn literal_uint(t2: &Type2) -> Option<u64> {
    match t2 {
        Type2::Value(Value::Int(i)) if *i >= 0 => Some(*i as u64),
        Type2::ParenType(inner) if inner.choices.len() == 1 => {
            let t1 = &inner.choices[0];
            if t1.constraint.is_some() {
                return None;
            }
            literal_uint(&t1.base)
        }
        _ => None,
    }
}

// ─── Monomorphization and splicing live in their own modules ──────────────────

impl Lowerer<'_> {
    fn monomorphize(&mut self) {
        super::mono::run(self);
    }

    fn splice_groups(&mut self) {
        super::splice::run_splice(self);
    }

    fn resolve_enums(&mut self) {
        super::splice::run_enums(self);
    }
}

// Visible to the sibling pass modules, which are part of lowering but large
// enough to warrant their own files.
impl Lowerer<'_> {
    pub(super) fn schema_mut(&mut self) -> &mut Schema {
        &mut self.schema
    }

    pub(super) fn schema_ref(&self) -> &Schema {
        &self.schema
    }

    pub(super) fn opts(&self) -> &LowerOptions {
        &self.opts
    }

    pub(super) fn push_diagnostic(&mut self, d: Diagnostic) {
        self.diagnostics.push(d);
    }

    pub(super) fn mono_memo(&mut self) -> &mut HashMap<(RuleId, Vec<NodeId>), RuleId> {
        &mut self.mono
    }

    pub(super) fn bump_instantiations(&mut self) -> bool {
        if self.instantiations >= self.opts.max_instantiations {
            return false;
        }
        self.instantiations += 1;
        true
    }

    pub(super) fn report_limit_once(&mut self, span: Span, message: String) {
        if self.limit_reported {
            return;
        }
        self.limit_reported = true;
        self.diagnostics.push(Diagnostic {
            level: Level::Error,
            span,
            message,
        });
    }

    pub(super) fn pending_span(&self, id: RuleId) -> Span {
        self.pending
            .get(id.0 as usize)
            .map(|p| p.span.clone())
            .unwrap_or_else(|| Span::new(0, 0))
    }

    pub(super) fn derive(&mut self, from: ProvId, pass: Pass) -> ProvId {
        self.schema.record_derived(from, pass)
    }

    pub(super) fn rule_name(&self, id: RuleId) -> &str {
        match self.schema.rule(id) {
            Some(r) => self.schema.name(r.name),
            None => "<invalid-rule>",
        }
    }

    pub(super) fn intern(&mut self, name: &str) -> Symbol {
        self.schema.intern_symbol(name)
    }
}

// ─── Facts placeholder ────────────────────────────────────────────────────────

/// Rebuild derived facts for `schema`, discarding whatever it held.
pub fn refresh_facts(schema: &mut Schema) {
    let facts: Facts = super::analyse::compute(schema);
    schema.set_facts(facts);
}
