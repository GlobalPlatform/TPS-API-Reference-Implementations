/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! A resolved intermediate representation for CDDL schemas.
//!
//! [`crate::ast`] is a faithful record of what the author wrote, which is what
//! a formatter, a syntax highlighter, and a source-accurate diagnostic all
//! need. It is the wrong input for a code generator, because nearly every
//! question a generator asks — *can these two choice arms be told apart by one
//! byte? is this map's key set fixed? is this rule recursive?* — requires
//! resolving names, expanding generics, splicing groups, and normalizing away
//! grammatical layering first. Doing that work inside the AST would destroy
//! source fidelity; doing it repeatedly inside each backend is what the current
//! generators do, and it is why they bail out on constructs the validator
//! accepts.
//!
//! The IR is therefore a separate representation. RFC 8610 Appendix C licenses
//! it: name substitution is stated to be *semantically* transparent ("the rule
//! name is replaced by the type or group it stands for"), so resolving a schema
//! into a flat arena preserves the language's meaning by construction.
//!
//! # Structure
//!
//! A [`Schema`] is a set of flat arenas plus a rule table. Nodes refer to one
//! another by `u32` index rather than by pointer, which is what lets a compiled
//! schema be serialized, placed in flash, and used in place on a `no_std`
//! target without relocation.
//!
//! # Pipeline
//!
//! ```text
//!   ast::Cddl ──lower──▶ Schema ──analyse──▶ Schema+Facts ──optimize──▶ Schema
//! ```
//!
//! Lowering (passes L1–L7, [`lower`](mod@lower)) is semantics-preserving and total: it
//! records problems as diagnostics rather than refusing to produce a schema, so
//! downstream tooling always has something to report against.
//!
//! See `CDDL_IR_DESIGN.md` for the full design, and §12 of that document for
//! the questions this work raises for the CDDL working group.

pub mod analyse;
pub mod discrim;
pub mod facts;
pub mod intern;
pub mod interp;
pub mod lower;
mod mono;
pub mod node;
pub mod optimize;
pub mod prov;
pub mod serialise;
mod splice;
pub mod validate;

pub use analyse::analyse;
pub use discrim::{Band, Layer, Overlap, Reason, Report as DiscrimReport, Site, discriminability};
pub use facts::{
    Facts, FieldPlan, FirstSet, Layout, MajorSet, Plans, Presence, Repeat, Repr, SizeHint,
};
pub use intern::{ByteArena, LitArena, SymbolArena};
pub use lower::{LowerOptions, LowerResult, lower, lower_with_options};
pub use node::{
    ChoiceId, CmpOp, CtlClass, CtlOp, Entry, EntryBody, Group, GroupChoice, GroupId, HeadSel, Key,
    Kind, Lit, LitId, Node, NodeId, Occur, Origin, ProvId, RuleBody, RuleDef, RuleId, StrId,
    Symbol,
};
pub use optimize::{OptOptions, OptStats, OptimizeResult, optimize};
pub use prov::{Pass, Prov, ProvOrigin, ProvenanceTable};
pub use serialise::{SerialiseError, from_bytes, to_bytes};
pub use validate::{Location, Strictness, Violation};

use std::collections::HashMap;

// ─── Schema ───────────────────────────────────────────────────────────────────

/// A resolved CDDL schema.
///
/// All arenas are append-only during lowering. Handles are stable for the
/// lifetime of a `Schema`, but are *not* stable across a transformation that
/// rebuilds it (hash-consing, dead-node elimination), so a handle must never be
/// stored outside a schema it was taken from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    nodes: Vec<Node>,
    groups: Vec<Group>,
    choices: Vec<GroupChoice>,
    rules: Vec<RuleDef>,
    by_name: HashMap<Symbol, RuleId>,
    symbols: SymbolArena,
    lits: LitArena,
    bytes: ByteArena,
    prov: ProvenanceTable,
    root: Option<RuleId>,
    facts: Facts,
}

impl Default for Schema {
    fn default() -> Self {
        Self::new()
    }
}

impl Schema {
    /// An empty schema.
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            groups: Vec::new(),
            choices: Vec::new(),
            rules: Vec::new(),
            by_name: HashMap::new(),
            symbols: SymbolArena::new(),
            lits: LitArena::new(),
            bytes: ByteArena::new(),
            prov: ProvenanceTable::new(),
            root: None,
            facts: Facts::default(),
        }
    }

    /// Assemble a schema from parts, for deserialization.
    ///
    /// Takes the name bindings explicitly rather than rederiving them by
    /// replaying [`Schema::push_rule`]: `push_rule` keeps the *first* binding
    /// of a name and [`Schema::rebind`] overrides it, so the binding table is
    /// not a function of the rule list alone.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        nodes: Vec<Node>,
        groups: Vec<Group>,
        choices: Vec<GroupChoice>,
        rules: Vec<RuleDef>,
        by_name: HashMap<Symbol, RuleId>,
        symbols: SymbolArena,
        lits: LitArena,
        bytes: ByteArena,
        prov: ProvenanceTable,
        root: Option<RuleId>,
        facts: Facts,
    ) -> Self {
        Self {
            nodes,
            groups,
            choices,
            rules,
            by_name,
            symbols,
            lits,
            bytes,
            prov,
            root,
            facts,
        }
    }

    // ── Arena reads ───────────────────────────────────────────────────────────

    /// The node behind `id`, or `None` if `id` is out of range.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0 as usize)
    }

    /// The group behind `id`, or `None` if `id` is out of range.
    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.get(id.0 as usize)
    }

    /// The group choice behind `id`, or `None` if `id` is out of range.
    pub fn choice(&self, id: ChoiceId) -> Option<&GroupChoice> {
        self.choices.get(id.0 as usize)
    }

    /// The rule behind `id`, or `None` if `id` is out of range.
    pub fn rule(&self, id: RuleId) -> Option<&RuleDef> {
        self.rules.get(id.0 as usize)
    }

    /// The literal behind `id`, or `None` if `id` is out of range.
    pub fn lit(&self, id: LitId) -> Option<Lit> {
        self.lits.get(id)
    }

    /// The bytes behind `id`, or `None` if `id` is out of range.
    pub fn bytes(&self, id: StrId) -> Option<&[u8]> {
        self.bytes.get(id)
    }

    /// The text behind `id`, or `None` if `id` is out of range or not UTF-8.
    pub fn text(&self, id: StrId) -> Option<&str> {
        self.bytes.get_str(id)
    }

    /// The name behind `sym`, or a placeholder if `sym` is out of range.
    pub fn name(&self, sym: Symbol) -> &str {
        self.symbols.name(sym)
    }

    /// The rule named `name`, if one is defined.
    pub fn lookup(&self, name: &str) -> Option<RuleId> {
        let sym = self.symbols.lookup(name)?;
        self.by_name.get(&sym).copied()
    }

    /// The rule with the interned name `sym`, if one is defined.
    pub fn lookup_sym(&self, sym: Symbol) -> Option<RuleId> {
        self.by_name.get(&sym).copied()
    }

    /// Every rule, with its handle, in definition order.
    pub fn rules(&self) -> impl Iterator<Item = (RuleId, &RuleDef)> {
        self.rules
            .iter()
            .enumerate()
            .map(|(i, r)| (RuleId(i as u32), r))
    }

    /// The number of rules defined.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// The number of nodes in the node arena.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The number of groups in the group arena.
    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    /// The number of group choices in the choice arena.
    pub fn choice_count(&self) -> usize {
        self.choices.len()
    }

    /// The schema's entry point, if one was nominated.
    ///
    /// RFC 8610 §3.1 makes the first rule of a document the entry point, but a
    /// caller validating against a named rule may nominate another, and a
    /// document may legitimately have no rules at all (RFC 9682 §3.1 permits an
    /// empty data model).
    pub fn root(&self) -> Option<RuleId> {
        self.root
    }

    /// Nominate `root` as the entry point.
    pub fn set_root(&mut self, root: Option<RuleId>) {
        self.root = root;
    }

    /// The provenance table.
    pub fn provenance(&self) -> &ProvenanceTable {
        &self.prov
    }

    /// The node arena.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The group arena.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The group-choice arena.
    pub fn choices(&self) -> &[GroupChoice] {
        &self.choices
    }

    /// The identifier arena.
    pub fn symbols(&self) -> &SymbolArena {
        &self.symbols
    }

    /// The literal arena.
    pub fn literals(&self) -> &LitArena {
        &self.lits
    }

    /// The byte-payload arena.
    pub fn byte_arena(&self) -> &ByteArena {
        &self.bytes
    }

    /// Every name binding, as `(name, rule)` pairs in unspecified order.
    pub fn name_bindings(&self) -> impl Iterator<Item = (Symbol, RuleId)> {
        self.by_name.iter().map(|(&s, &r)| (s, r))
    }

    /// The source span of `id`, if it has one.
    pub fn span_of(&self, id: ProvId) -> Option<crate::ast::Span> {
        self.prov.resolve_span(id)
    }

    /// The derived facts, which may be empty if no analysis has run.
    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    /// Replace the derived facts.
    pub fn set_facts(&mut self, facts: Facts) {
        self.facts = facts;
    }

    // ── Arena writes ──────────────────────────────────────────────────────────

    /// Append `node`, returning its handle.
    ///
    /// Deliberately not deduplicating: hash-consing is optimization O9, run
    /// once over a complete schema, and interleaving it with lowering would
    /// merge nodes that differ only in provenance, which is exactly the
    /// information diagnostics need while lowering is still in progress.
    pub fn push_node(&mut self, node: Node) -> NodeId {
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(node);
        id
    }

    /// Append `group`, returning its handle.
    pub fn push_group(&mut self, group: Group) -> GroupId {
        let id = GroupId(self.groups.len() as u32);
        self.groups.push(group);
        id
    }

    /// Append `choice`, returning its handle.
    pub fn push_choice(&mut self, choice: GroupChoice) -> ChoiceId {
        let id = ChoiceId(self.choices.len() as u32);
        self.choices.push(choice);
        id
    }

    /// Append `rule`, returning its handle.
    ///
    /// If a rule of the same name already exists its name binding is *not*
    /// replaced; callers that intend a redefinition must use
    /// [`Schema::rebind`]. Keeping the old binding means a redefinition cannot
    /// silently capture references that were already resolved.
    pub fn push_rule(&mut self, rule: RuleDef) -> RuleId {
        let id = RuleId(self.rules.len() as u32);
        self.by_name.entry(rule.name).or_insert(id);
        self.rules.push(rule);
        id
    }

    /// Point the name of `id`'s rule at `id`, displacing any earlier binding.
    pub fn rebind(&mut self, id: RuleId) {
        if let Some(rule) = self.rules.get(id.0 as usize) {
            self.by_name.insert(rule.name, id);
        }
    }

    /// Overwrite the node at `id`.
    ///
    /// In-place mutation is how transformations that preserve a node's identity
    /// (constant folding, choice flattening) avoid rewriting every reference to
    /// it. Facts are invalidated, because any node change may change them.
    pub fn replace_node(&mut self, id: NodeId, node: Node) -> bool {
        match self.nodes.get_mut(id.0 as usize) {
            Some(slot) => {
                *slot = node;
                self.facts.invalidate();
                true
            }
            None => false,
        }
    }

    /// Overwrite the group choice at `id`.
    pub fn replace_choice(&mut self, id: ChoiceId, choice: GroupChoice) -> bool {
        match self.choices.get_mut(id.0 as usize) {
            Some(slot) => {
                *slot = choice;
                self.facts.invalidate();
                true
            }
            None => false,
        }
    }

    /// Overwrite the group at `id`.
    pub fn replace_group(&mut self, id: GroupId, group: Group) -> bool {
        match self.groups.get_mut(id.0 as usize) {
            Some(slot) => {
                *slot = group;
                self.facts.invalidate();
                true
            }
            None => false,
        }
    }

    /// Set the inferred kind of `id`'s rule.
    pub fn set_kind(&mut self, id: RuleId, kind: Kind) -> bool {
        match self.rules.get_mut(id.0 as usize) {
            Some(rule) => {
                rule.kind = kind;
                true
            }
            None => false,
        }
    }

    /// Set the body of `id`'s rule.
    pub fn set_rule_body(&mut self, id: RuleId, body: RuleBody) -> bool {
        match self.rules.get_mut(id.0 as usize) {
            Some(rule) => {
                rule.body = body;
                self.facts.invalidate();
                true
            }
            None => false,
        }
    }

    /// Set the generic parameter names of `id`'s rule.
    pub fn set_rule_params(&mut self, id: RuleId, params: Box<[Symbol]>) -> bool {
        match self.rules.get_mut(id.0 as usize) {
            Some(rule) => {
                rule.params = params;
                true
            }
            None => false,
        }
    }

    /// Set the provenance of `id`'s rule.
    pub fn set_rule_prov(&mut self, id: RuleId, prov: ProvId) -> bool {
        match self.rules.get_mut(id.0 as usize) {
            Some(rule) => {
                rule.prov = prov;
                true
            }
            None => false,
        }
    }

    // ── Interning ─────────────────────────────────────────────────────────────

    /// Intern an identifier.
    pub fn intern_symbol(&mut self, name: &str) -> Symbol {
        self.symbols.intern(name)
    }

    /// Intern a literal.
    pub fn intern_lit(&mut self, lit: Lit) -> LitId {
        self.lits.intern(lit)
    }

    /// Intern a text payload and wrap it as a text literal.
    pub fn intern_text(&mut self, s: &str) -> LitId {
        let str_id = self.bytes.intern_str(s);
        self.lits.intern(Lit::Text(str_id))
    }

    /// Intern a byte payload and wrap it as a byte-string literal.
    pub fn intern_bytes(&mut self, b: &[u8]) -> LitId {
        let str_id = self.bytes.intern(b);
        self.lits.intern(Lit::Bytes(str_id))
    }

    /// Record a source location.
    pub fn record_source(&mut self, span: &crate::ast::Span) -> ProvId {
        self.prov.source(span)
    }

    /// Record a prelude location.
    pub fn record_prelude(&mut self, span: &crate::ast::Span) -> ProvId {
        self.prov.prelude(span)
    }

    /// Record a location derived from `from` by `pass`.
    pub fn record_derived(&mut self, from: ProvId, pass: Pass) -> ProvId {
        self.prov.derive(from, pass)
    }

    /// Record a location-free synthesized node.
    pub fn record_synthetic(&mut self, pass: Pass) -> ProvId {
        self.prov.synthetic(pass)
    }

    // ── Convenience ───────────────────────────────────────────────────────────

    /// Follow [`Node::Ref`] chains from `id` to the first node that is not a
    /// reference, or `None` if the chain is broken or cyclic.
    ///
    /// A cycle here is a schema such as `a = b`, `b = a`: well-formed by the
    /// grammar, but with no data item that could ever match it. Returning
    /// `None` rather than looping is what lets `validate` report it.
    pub fn resolve(&self, id: NodeId) -> Option<(NodeId, &Node)> {
        let mut cur = id;
        for _ in 0..=self.rules.len() {
            match self.node(cur)? {
                Node::Ref(rule) => match &self.rule(*rule)?.body {
                    RuleBody::Type(next) => cur = *next,
                    RuleBody::Group(_) => return None,
                },
                other => return Some((cur, other)),
            }
        }
        None
    }

    /// The entries of every choice of `group`, flattened in choice order.
    ///
    /// For walking a group without caring which alternative an entry belongs
    /// to — reachability, for instance. Anything that *matches* must keep the
    /// choices apart, because RFC 8610 Appendix C gives them PEG semantics.
    pub fn group_entries(&self, group: GroupId) -> impl Iterator<Item = &Entry> {
        self.group(group)
            .map(|g| g.choices.as_ref())
            .unwrap_or(&[])
            .iter()
            .filter_map(|&c| self.choice(c))
            .flat_map(|c| c.entries.iter())
    }
}
