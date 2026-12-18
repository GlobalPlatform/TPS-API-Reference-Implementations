/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Phase 3: match a decoded CBOR value against a CDDL schema.
//!
//! The public entry point is [`check_cbor`].  It returns a list of
//! [`CborMismatch`] values — one per structural inconsistency found.  An
//! empty list means the value conforms to the schema.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;
use std::ops::Range;

use tps_minicbor::{DecodeError, Decoder, Float, Item};

use crate::{
    Config,
    ast::{
        Cddl, Constraint, ConstraintOp, GenericArg, Group, GroupNode, GrpChoice, GrpEnt,
        GrpEntBody, HeadNumber, MemberKey, Occur, Rule, RuleBody, Span, Type, Type1, Type2,
        UnwrapTarget, Value, generic_bindings, resolve_array_group, resolve_map_group,
        resolve_unwrap, substitute_generic_grpent, substitute_generic_type,
    },
    validator::prelude_ast,
};

// ─── Public types ──────────────────────────────────────────────────────────

/// A single mismatch between a CBOR value and the expected CDDL schema.
///
/// Mismatches are returned by [`check_cbor`].  The `path` field uses a
/// dot-separated / bracket-indexed syntax (e.g. `root.addr[2]`) so that
/// error messages can point to the exact location within a nested structure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CborMismatch {
    /// JSON-pointer-like path to the mismatching value (e.g. `root.addr[2]`).
    pub path: String,
    /// Human-readable description of what was expected.
    pub expected: String,
    /// Human-readable description of what was found.
    pub got: String,
}

/// Absolute byte range of a CBOR value within the original input buffer, as
/// recorded by [`check_cbor_traced`]. Mirrors the CDDL-side [`Span`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CborSpan {
    /// Byte offset of the first byte (inclusive).
    pub start: usize,
    /// Byte offset just past the last byte (exclusive).
    pub end: usize,
}

/// The result of a single rule-match attempt, recorded by [`check_cbor_traced`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceOutcome {
    /// The rule was entered; its outcome is recorded separately once known.
    Attempt,
    /// The rule matched — no new mismatches were recorded while matching it.
    Match,
    /// The rule failed — at least one new mismatch was recorded while matching it.
    Fail,
}

/// A single step in a [`check_cbor_traced`] validation trace: one attempt to
/// match `rule_name` against the CBOR value at `path`.
#[derive(Debug, Clone)]
pub struct TraceEvent {
    /// Name of the rule being matched.
    pub rule_name: String,
    /// JSON-pointer-like path to the CBOR value being matched, as in [`CborMismatch::path`].
    pub path: String,
    /// Source span of the rule's own definition, if the rule is a normal
    /// (non-prelude) named rule.
    pub span: Option<Span>,
    /// Absolute byte range, within the original CBOR input, of the value
    /// being matched at `path`.
    pub cbor_span: Option<CborSpan>,
    /// Whether this attempt matched or failed.
    pub outcome: TraceOutcome,
    /// Call-stack depth at which this rule was entered (root rule = 0).
    pub depth: usize,
}

// ─── Public entry point ────────────────────────────────────────────────────

/// Validate a CBOR-encoded byte slice against a CDDL schema.
///
/// `root` selects the rule to validate against; `None` uses the first rule
/// in the schema.  Returns `Ok(Vec::new())` when the value conforms to the
/// schema, `Ok(mismatches)` when it does not, and `Err(message)` when `cbor`
/// is not valid CBOR.
///
/// # Examples
///
/// ```
/// use tps_cddl::{lex, build_cddl, check_cbor, Config};
///
/// let schema_src = "x = uint";
/// let pairs = lex(schema_src).unwrap();
/// let schema = build_cddl(pairs).unwrap();
///
/// // CBOR encoding of the integer 42 (major type 0, value 42 = 0x18 0x2a)
/// let cbor_42: &[u8] = &[0x18, 0x2a];
/// let mismatches = check_cbor(cbor_42, &schema, None, &Config::strict()).unwrap();
/// assert!(mismatches.is_empty());
/// ```
pub fn check_cbor(
    cbor: &[u8],
    cddl: &Cddl,
    root: Option<&str>,
    config: &Config,
) -> Result<Vec<CborMismatch>, String> {
    run(cbor, cddl, root, config, false).map(|(mismatches, _)| mismatches)
}

/// Like [`check_cbor`], but also returns a step-by-step trace of every rule
/// match attempted while validating, in the order they were attempted.
///
/// Useful for debugging why a schema does or doesn't match: each
/// [`TraceEvent`] records which rule was tried, at what path, and whether it
/// matched or failed.
pub fn check_cbor_traced(
    cbor: &[u8],
    cddl: &Cddl,
    root: Option<&str>,
    config: &Config,
) -> Result<(Vec<CborMismatch>, Vec<TraceEvent>), String> {
    run(cbor, cddl, root, config, true)
}

fn run(
    cbor: &[u8],
    cddl: &Cddl,
    root: Option<&str>,
    _config: &Config,
    trace: bool,
) -> Result<(Vec<CborMismatch>, Vec<TraceEvent>), String> {
    let root_name = match resolve_root(cddl, root) {
        Some(n) => n,
        None => {
            // `resolve_root` returns None for two quite different reasons: the schema defines no
            // rules at all, or it defines plenty but none by the requested name. Reporting both as
            // "empty schema" sent callers hunting for a problem in a schema that was perfectly
            // fine -- the message is at its most misleading exactly when the schema is largest.
            let mismatch = match root {
                Some(name) if !cddl.rules.is_empty() => CborMismatch {
                    path: String::new(),
                    expected: format!("a rule named `{name}`"),
                    got: format!(
                        "a schema defining {} rule{}, none of them `{name}`",
                        cddl.rules.len(),
                        if cddl.rules.len() == 1 { "" } else { "s" }
                    ),
                },
                // Either no root was requested and there is no first rule to fall back to, or one
                // was requested and the schema is genuinely empty. Both really are empty schemas.
                _ => CborMismatch {
                    path: String::new(),
                    expected: "a non-empty CDDL schema".into(),
                    got: "empty schema".into(),
                },
            };
            return Ok((vec![mismatch], Vec::new()));
        }
    };

    let item = Decoder::new(cbor)
        .decode()
        .map_err(|e| format!("CBOR decode error: {e:?}"))?;

    let mut ctx = MatchCtx::new(cddl, trace);
    let root_span = CborSpan {
        start: 0,
        end: cbor.len(),
    };
    ctx.match_rule_name(&item, root_name, root_name, root_span);
    Ok((ctx.mismatches, ctx.trace.unwrap_or_default()))
}

// ─── Internal context ──────────────────────────────────────────────────────

/// Cap on named-rule recursion depth (see [`MatchCtx::match_rule_name`] and
/// [`MatchCtx::match_generic_instantiation`]).
///
/// `in_progress` only catches a rule that revisits itself at the same data
/// position; a schema with a long chain of distinct alias rules (`a0 = a1`,
/// `a1 = a2`, ...) recurses once per rule with nothing repeated for it to
/// catch and no corresponding CBOR nesting to bound it, so an independent
/// depth cap is needed here
/// regardless of `tps_minicbor`'s own CBOR-nesting depth limit. The same
/// applies to a chain of distinct generic instantiations (`w0<a> = a`,
/// `w1<a> = w0<a>`, ...) — `match_generic_instantiation` recurses via
/// `match_type`/`match_array_group`/`match_map_group` without ever routing
/// back through `match_rule_name`'s own check, so it tracks `depth` itself
/// too rather than relying on the caller to have already bumped it.
const MAX_MATCH_DEPTH: usize = 64;

/// One decoded map pair, with the byte range of each half.
///
/// Both spans are carried because both halves are matched against a type, and
/// a span is how [`MatchCtx::in_progress`] tells one data position from
/// another.
struct MapPair<'a> {
    key: Item<'a>,
    key_span: CborSpan,
    value: Item<'a>,
    value_span: CborSpan,
}

/// Which of a map's pairs the group has claimed so far, and the value failures
/// it has deferred.
///
/// One struct rather than two parallel vectors because a group repetition is
/// tried on a *copy* of the whole state and committed only if it matched, and
/// the two have to be rolled back together.
#[derive(Clone)]
struct MapClaims {
    /// Whether the pair at this index has been claimed by some entry.
    consumed: Vec<bool>,
    /// A key whose value fails an entry's value type, even though the key
    /// itself matched that entry's key pattern, isn't necessarily an error
    /// yet — a different (e.g. more permissive) entry appearing later may
    /// still claim it. The first such failure per key is remembered here so it
    /// can be reported precisely if no entry ends up consuming the key, instead
    /// of silently discarding real mismatch detail.
    pending_mismatch: Vec<Option<Vec<CborMismatch>>>,
}

impl MapClaims {
    fn new(pairs: usize) -> Self {
        Self {
            consumed: vec![false; pairs],
            pending_mismatch: vec![None; pairs],
        }
    }
}

struct MatchCtx<'c> {
    cddl: &'c Cddl,
    mismatches: Vec<CborMismatch>,
    /// Rule names currently on the call stack, each paired with the byte range
    /// of the data item it is being matched against — used for cycle
    /// detection.
    ///
    /// The position is what makes the set a cycle detector rather than a
    /// recursion ban. RFC 8610 §3.1 places no limit on recursion and Appendix C
    /// requires every array element to be matched, so `a = [any, * a]` must
    /// re-enter `a` for each element; what cannot be decided is a rule that
    /// refers to itself *without* consuming any data (`a = a / int`), and that
    /// is exactly a repeat of the same `(name, span)` pair. Recursion that
    /// descends into the data terminates on its own, because each level
    /// consumes a container and CBOR nesting is finite.
    in_progress: HashSet<(String, usize, usize)>,
    /// `Some` only when tracing is enabled; kept as `None` otherwise so the
    /// untraced path has zero extra overhead.
    trace: Option<Vec<TraceEvent>>,
    /// Current call-stack depth of named-rule recursion, tracked
    /// unconditionally (not just while tracing) so [`MAX_MATCH_DEPTH`] can
    /// be enforced; trace events additionally read it when tracing.
    depth: usize,
}

impl<'c> MatchCtx<'c> {
    fn new(cddl: &'c Cddl, trace: bool) -> Self {
        Self {
            cddl,
            mismatches: Vec::new(),
            in_progress: HashSet::new(),
            trace: if trace { Some(Vec::new()) } else { None },
            depth: 0,
        }
    }

    fn mismatch(&mut self, path: &str, expected: impl Into<String>, got: impl Into<String>) {
        self.mismatches.push(CborMismatch {
            path: path.to_string(),
            expected: expected.into(),
            got: got.into(),
        });
    }

    // ── Rule lookup ─────────────────────────────────────────────────────

    /// The document's own rules of this name, and only the document's.
    ///
    /// Kept separate from [`MatchCtx::resolve_rules`] because two callers must
    /// not see the prelude: [`TraceEvent::span`] promises a span in the source
    /// the caller handed in, and a prelude rule's span points into
    /// `validator::PRELUDE` instead, which would have a trace view highlight an
    /// unrelated range of the user's file.
    fn find_rules(&self, name: &str) -> Vec<&'c Rule> {
        self.cddl.rules.iter().filter(|r| r.name == name).collect()
    }

    /// The rules this name denotes: the document's, or the standard prelude's
    /// where the document defines none.
    ///
    /// RFC 8610 Appendix D is normative CDDL and this crate already carries it
    /// verbatim (`validator::PRELUDE`), so a prelude name is resolved by
    /// *reading* it rather than from a second, hand-written copy — which is
    /// what D9 in `CBOR_CHECK_DEFECTS.md` was: twenty names whose tag number
    /// was checked without its content, or that were missing, or that held the
    /// tagged content type where the name denotes the tag.
    ///
    /// The document is consulted first, so a document that defines a prelude
    /// name shadows it. Appendix D calls the prelude "fixed" and says nothing
    /// about overriding; document-first is the precedence every other name
    /// lookup here already uses.
    fn resolve_rules(&self, name: &str) -> Vec<&'c Rule> {
        let own = self.find_rules(name);
        if !own.is_empty() {
            return own;
        }
        prelude_ast()
            .rules
            .iter()
            .filter(|r| r.name == name)
            .collect()
    }

    /// Resolve a range/size-control bound to a number, following named rule
    /// references (RFC 8610 §2.2.2.1's `first-non-byte = 256` pattern) as
    /// well as literals. Bounded by [`MAX_MATCH_DEPTH`] to guard against
    /// reference cycles.
    ///
    /// The result keeps the bound's numeric class, because §2.2.2.1 makes
    /// that class part of the range type and the alias chain is where it is
    /// decided: `byte = 0..max-byte` with `max-byte = 255` is an integer
    /// range even though nothing at the use site says so.
    fn resolve_type2_as_num(&self, t2: &Type2, depth: usize) -> Option<Num> {
        if depth >= MAX_MATCH_DEPTH {
            return None;
        }
        match t2 {
            Type2::Value(v) => value_as_num(v),
            Type2::Typename {
                name, args: None, ..
            } => {
                let rule = self.find_rules(name).into_iter().next()?;
                if rule.generic_parm.is_some() {
                    return None;
                }
                match &rule.body {
                    RuleBody::Type(ty)
                        if ty.choices.len() == 1 && ty.choices[0].constraint.is_none() =>
                    {
                        self.resolve_type2_as_num(&ty.choices[0].base, depth + 1)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    // ── Top-level dispatchers ───────────────────────────────────────────

    fn match_rule_name(&mut self, item: &Item<'_>, name: &str, path: &str, span: CborSpan) {
        if self.depth >= MAX_MATCH_DEPTH {
            self.mismatch(
                path,
                format!("type `{name}`"),
                "schema nesting too deep".to_string(),
            );
            return;
        }

        if self.trace.is_none() {
            self.depth += 1;
            self.match_rule_name_inner(item, name, path, span);
            self.depth -= 1;
            return;
        }

        let rule_span = self.find_rules(name).first().map(|r| r.span.clone());
        let depth = self.depth;
        self.trace.as_mut().unwrap().push(TraceEvent {
            rule_name: name.to_string(),
            path: path.to_string(),
            span: rule_span.clone(),
            cbor_span: Some(span),
            outcome: TraceOutcome::Attempt,
            depth,
        });

        let before = self.mismatches.len();
        self.depth += 1;
        self.match_rule_name_inner(item, name, path, span);
        self.depth -= 1;

        let outcome = if self.mismatches.len() > before {
            TraceOutcome::Fail
        } else {
            TraceOutcome::Match
        };
        self.trace.as_mut().unwrap().push(TraceEvent {
            rule_name: name.to_string(),
            path: path.to_string(),
            span: rule_span,
            cbor_span: Some(span),
            outcome,
            depth,
        });
    }

    fn match_rule_name_inner(&mut self, item: &Item<'_>, name: &str, path: &str, span: CborSpan) {
        if let Some(prelude_match) = self.match_prelude(item, name) {
            if !prelude_match {
                self.mismatch(path, format!("type `{name}`"), item_description(item));
            }
            return;
        }

        // A cycle at the *same* data position: the rule is defined in terms of
        // itself with nothing consumed in between, so there is no verdict to
        // reach. Report it rather than returning, since returning without a
        // mismatch is this matcher's way of saying "matches" and it has no
        // third verdict — a schema whose recursion cannot be decided must not
        // quietly validate everything.
        let in_progress_key = (name.to_string(), span.start, span.end);
        if self.in_progress.contains(&in_progress_key) {
            self.mismatch(
                path,
                format!("type `{name}`"),
                "unresolvable schema recursion: the rule refers to itself at the same position"
                    .to_string(),
            );
            return;
        }

        let rules = self.resolve_rules(name);
        if rules.is_empty() {
            self.mismatch(path, format!("type `{name}`"), "undefined rule".to_string());
            return;
        }

        if rules.iter().any(|r| r.generic_parm.is_some()) {
            // Generic rules not supported in Phase 3 — match any
            return;
        }

        self.in_progress.insert(in_progress_key.clone());

        if rules.len() == 1 {
            let body = rules[0].body.clone();
            self.match_rule_body(item, body, name, path, span);
        } else {
            // Multiple definitions via /= or //= — synthesize a union.
            let mut type_choices: Vec<crate::ast::Type1> = Vec::new();
            let mut group_choices: Vec<GrpChoice> = Vec::new();
            let mut has_group = false;

            for rule in &rules {
                match &rule.body {
                    RuleBody::Type(t) => {
                        for choice in &t.choices {
                            type_choices.push(choice.clone());
                        }
                    }
                    RuleBody::Group(grp_ent) => {
                        has_group = true;
                        group_choices.push(GrpChoice {
                            entries: vec![grp_ent.clone()],
                            span: grp_ent.span.clone(),
                        });
                    }
                }
            }

            if has_group {
                let ast_span = rules[0].span.clone();
                let fake_group = Group {
                    choices: group_choices,
                    span: ast_span,
                };
                match item {
                    Item::Array(_) => self.match_array_group(item, &fake_group, path, span),
                    Item::Map(_) => self.match_map_group(item, &fake_group, path, span),
                    _ => self.mismatch(path, format!("group `{name}`"), item_description(item)),
                }
            } else {
                let ast_span = rules[0].span.clone();
                let union_type = crate::ast::Type {
                    choices: type_choices,
                    span: ast_span,
                };
                self.match_type(item, &union_type, path, span);
            }
        }

        self.in_progress.remove(&in_progress_key);
    }

    /// Match a generic instantiation (RFC 8610 §3.10), e.g. `pair<uint,tstr>`
    /// against a rule `pair<a,b> = [a, b]`: bind the rule's generic
    /// parameters to the supplied arguments and substitute them throughout
    /// the rule body before matching, rather than accepting `any` as the
    /// previous behaviour did.
    ///
    /// Falls back to accepting `any` (returning without recording a
    /// mismatch) when the name doesn't resolve to exactly one generic rule,
    /// or when the argument count doesn't match the parameter count — the
    /// latter is Finding 8's arity check, handled separately in the
    /// validator so this matcher doesn't need to double-report it.
    fn match_generic_instantiation(
        &mut self,
        item: &Item<'_>,
        name: &str,
        args: &GenericArg,
        path: &str,
        span: CborSpan,
    ) {
        if self.depth >= MAX_MATCH_DEPTH {
            self.mismatch(
                path,
                format!("type `{name}`"),
                "schema nesting too deep".to_string(),
            );
            return;
        }

        let rules = self.find_rules(name);
        let [rule] = rules.as_slice() else {
            return;
        };
        let Some(parm) = &rule.generic_parm else {
            return;
        };
        let Some(bindings) = generic_bindings(parm, args) else {
            return;
        };

        self.depth += 1;
        match &rule.body {
            RuleBody::Type(t) => {
                let substituted = substitute_generic_type(t, &bindings);
                self.match_type(item, &substituted, path, span);
            }
            RuleBody::Group(grp_ent) => {
                let substituted = substitute_generic_grpent(grp_ent, &bindings);
                let ast_span = substituted.span.clone();
                let fake_group = Group {
                    choices: vec![GrpChoice {
                        entries: vec![substituted],
                        span: ast_span.clone(),
                    }],
                    span: ast_span,
                };
                match item {
                    Item::Array(_) => self.match_array_group(item, &fake_group, path, span),
                    Item::Map(_) => self.match_map_group(item, &fake_group, path, span),
                    _ => self.mismatch(path, format!("group `{name}`"), item_description(item)),
                }
            }
        }
        self.depth -= 1;
    }

    fn match_rule_body(
        &mut self,
        item: &Item<'_>,
        body: RuleBody,
        name: &str,
        path: &str,
        span: CborSpan,
    ) {
        match body {
            RuleBody::Type(t) => self.match_type(item, &t, path, span),
            RuleBody::Group(grp_ent) => {
                let ast_span = grp_ent.span.clone();
                let fake_group = Group {
                    choices: vec![GrpChoice {
                        entries: vec![grp_ent],
                        span: ast_span.clone(),
                    }],
                    span: ast_span,
                };
                match item {
                    Item::Array(_) => self.match_array_group(item, &fake_group, path, span),
                    Item::Map(_) => self.match_map_group(item, &fake_group, path, span),
                    _ => self.mismatch(path, format!("group `{name}`"), item_description(item)),
                }
            }
        }
    }

    /// A fast path for the prelude names Appendix D writes directly in terms of
    /// a CBOR major type.
    ///
    /// Returns `Some(true)` if the name matches, `Some(false)` if it does not,
    /// and `None` if this fast path does not cover the name — which is not the
    /// same as "not a prelude name". Every name here is one whose Appendix D
    /// definition is a bare `#N` or `#7.N`, where the major type *is* the whole
    /// of the constraint and there is nothing for a table to get wrong; the
    /// names it does not cover are resolved by reading Appendix D itself, in
    /// [`MatchCtx::resolve_rules`].
    ///
    /// That split is the point. The tag-based half of this table was D9: it
    /// checked `tdate`'s tag number and never its content, shared one arm
    /// between `tdate` and `time` so each accepted the other's tag, omitted
    /// seven names so that a schema relying on them was reported as an
    /// `undefined rule`, and held the tagged *content* type for seven more, so
    /// that `uri` rejected `32("…")` and accepted a bare `"…"`. A table is a
    /// second copy of a normative document, and the second copy is the one that
    /// goes wrong; the names left here are the ones where there is no second
    /// reading to diverge from.
    ///
    /// This runs before [`MatchCtx::resolve_rules`], so a document that defines
    /// one of the names left here does not override it, where one that defines
    /// any other prelude name does shadow the prelude rule. The validator does
    /// not diagnose either case — `prelude_names` is a separate set from the
    /// `defined` map its duplicate-`=` check consults, so `a = tdate` with
    /// `tdate = int` alongside it raises nothing. The asymmetry is therefore
    /// reachable, is pre-existing, and is noted rather than relied on: Appendix D
    /// calls the prelude fixed and says nothing about overriding it, so there is
    /// no reading to follow here until one is written down.
    fn match_prelude(&self, item: &Item<'_>, name: &str) -> Option<bool> {
        let ok = match name {
            "any" => true,
            "uint" => matches!(item, Item::Unsigned(_)),
            "nint" => matches!(item, Item::Negative(_)),
            "int" => matches!(item, Item::Unsigned(_) | Item::Negative(_)),
            "bstr" | "bytes" => matches!(item, Item::Bytes(_)),
            "tstr" | "text" => matches!(item, Item::Text(_)),
            "float16" => matches!(item, Item::Float(Float::F16(_))),
            "float32" => matches!(item, Item::Float(Float::F32(_))),
            "float64" => matches!(item, Item::Float(Float::F64(_))),
            "float" => matches!(item, Item::Float(_)),
            "number" => {
                matches!(item, Item::Unsigned(_) | Item::Negative(_) | Item::Float(_))
            }
            "bool" => matches!(item, Item::Bool(_)),
            "false" => matches!(item, Item::Bool(false)),
            "true" => matches!(item, Item::Bool(true)),
            "nil" | "null" => matches!(item, Item::Null),
            "undefined" => matches!(item, Item::Undefined),
            // Every other prelude name — the tag-based ones, and the choices
            // built over them — resolves through Appendix D's own CDDL in
            // `MatchCtx::resolve_rules`. Returning `None` here is what sends it
            // there.
            _ => return None,
        };
        Some(ok)
    }

    fn match_type(&mut self, item: &Item<'_>, ty: &Type, path: &str, span: CborSpan) {
        if ty.choices.len() == 1 {
            self.match_type1(item, &ty.choices[0], path, span);
            return;
        }

        // Union: succeed at first matching choice.
        let save_len = self.mismatches.len();
        for choice in &ty.choices {
            let before = self.mismatches.len();
            self.match_type1(item, choice, path, span);
            if self.mismatches.len() == before {
                // This choice matched — strip any mismatches from earlier attempts.
                // (There can't be any new ones since `before == save_len` on the
                // first iteration and we return on first match.)
                return;
            }
            // Roll back mismatches from this failed attempt.
            self.mismatches.truncate(before);
        }
        // All choices failed.
        let choices: Vec<String> = ty.choices.iter().map(type1_description).collect();
        self.mismatch(path, choices.join(" / "), item_description(item));
        // Restore to save_len (we already truncated to before on each failure,
        // so len == save_len now, but be explicit).
        self.mismatches.truncate(save_len + 1); // keep the one we just added
    }

    fn match_type1(&mut self, item: &Item<'_>, t1: &Type1, path: &str, span: CborSpan) {
        if let Some(constraint) = &t1.constraint {
            // Range constraint: base is lower bound, constraint.target is upper bound.
            if matches!(
                constraint.op,
                ConstraintOp::RangeInclusive | ConstraintOp::RangeExclusive
            ) {
                self.check_full_range(item, &t1.base, constraint, path);
                return;
            }
        }

        // Non-range: base must match exactly, then check constraint.
        let before = self.mismatches.len();
        self.match_type2(item, &t1.base, path, span);
        if self.mismatches.len() > before {
            return;
        }
        if let Some(constraint) = &t1.constraint {
            self.check_constraint(item, constraint, path, span);
        }
    }

    fn match_type2(&mut self, item: &Item<'_>, t2: &Type2, path: &str, span: CborSpan) {
        match t2 {
            Type2::Any(_) => {}

            Type2::Value(v) => self.match_value_literal(item, v, path),

            Type2::Typename { name, args, .. } => match args {
                Some(ga) => self.match_generic_instantiation(item, name, ga, path, span),
                None => self.match_rule_name(item, name, path, span),
            },

            Type2::ParenType(ty) => self.match_type(item, ty, path, span),

            Type2::Map(g) => match item {
                Item::Map(_) => self.match_map_group(item, g, path, span),
                _ => self.mismatch(path, "map", item_description(item)),
            },

            Type2::Array(g) => match item {
                Item::Array(_) => self.match_array_group(item, g, path, span),
                _ => self.mismatch(path, "array", item_description(item)),
            },

            Type2::Tagged { tag, inner, .. } => {
                self.match_tagged(item, tag.as_ref(), inner, path, span)
            }

            Type2::MajorType { major, ai, .. } => self.match_major_type(item, *major, ai, path),

            Type2::EnumGroup(g) => self.match_enum_group(item, g, path, span),

            Type2::EnumRef { name, args, .. } => match args {
                // A generic group enumeration, left alone the way the rest of
                // the matcher leaves an uninstantiated generic alone.
                Some(_) => {}
                None => self.match_enum_ref(item, name, path, span),
            },

            Type2::Unwrap { name, args, .. } => {
                if args.is_some() {
                    return;
                }
                // RFC 8610 §3.7 makes `~` two-valued: unwrapping a tag yields
                // the tagged *type* (so `~time` is `number` and the tag is
                // *not* on the wire); unwrapping a map or array yields a
                // group. `resolve_unwrap` is the shared reading.
                match resolve_unwrap(self.cddl, name) {
                    UnwrapTarget::Type(Some(ty)) => self.match_type(item, ty, path, span),
                    // `~t` where `t = #6` / `#6.N` — any data item.
                    UnwrapTarget::Type(None) => {}
                    // The group result is only meaningful as a group entry,
                    // where `resolve_map_group`/`resolve_array_group`
                    // splice it before matching ever reaches here. Arriving
                    // here means `~map` was written in a type position,
                    // where there is no group to splice it into.
                    UnwrapTarget::Group(_) => self.mismatch(
                        path,
                        format!("`~{name}` as a type"),
                        format!(
                            "`{name}` is a map, array or group, so `~{name}` is a group \
                             (RFC 8610 §3.7) and can only appear as a group entry"
                        ),
                    ),
                    UnwrapTarget::Unsupported(reason) => {
                        self.mismatch(path, "a resolvable unwrap", reason)
                    }
                }
            }
        }
    }

    // ── Literal value matching ──────────────────────────────────────────

    fn match_value_literal(&mut self, item: &Item<'_>, v: &Value, path: &str) {
        let matches = match v {
            Value::Int(n) => {
                if *n >= 0 {
                    matches!(item, Item::Unsigned(u) if *u == *n as u64)
                } else {
                    // CBOR negative: -1 - n  =>  Item::Negative(n) where n = -1 - cbor_n
                    // tps_minicbor stores as i64 directly
                    matches!(item, Item::Negative(i) if *i == *n)
                }
            }
            Value::Float(f) => match item {
                Item::Float(fl) => float_to_f64(fl) == *f,
                _ => false,
            },
            Value::Text(s) => matches!(item, Item::Text(t) if *t == s.as_str()),
            Value::Bytes(b) => matches!(item, Item::Bytes(bs) if *bs == b.bytes.as_slice()),
        };
        if !matches {
            self.mismatch(path, value_description(v), item_description(item));
        }
    }

    // ── Tag matching ────────────────────────────────────────────────────

    fn match_tagged(
        &mut self,
        item: &Item<'_>,
        tag: Option<&HeadNumber>,
        inner: &Type,
        path: &str,
        span: CborSpan,
    ) {
        match item {
            Item::Tag(t) => {
                // Check tag number if specified.
                if let Some(head) = tag {
                    match head {
                        HeadNumber::Literal(n) => {
                            if t.tag != *n {
                                self.mismatch(path, format!("tag #{n}"), format!("tag #{}", t.tag));
                                return;
                            }
                        }
                        HeadNumber::Type(ty) => {
                            let tag_item = Item::Unsigned(t.tag);
                            let before = self.mismatches.len();
                            self.match_type(&tag_item, ty, path, span);
                            if self.mismatches.len() > before {
                                self.mismatches.truncate(before);
                                let choices: Vec<String> =
                                    ty.choices.iter().map(type1_description).collect();
                                self.mismatch(
                                    path,
                                    format!("tag matching {}", choices.join(" / ")),
                                    format!("tag #{}", t.tag),
                                );
                                return;
                            }
                        }
                    }
                }
                // Decode and check inner item.
                match t.item_with_span() {
                    Ok((inner_item, inner_span)) => {
                        let inner_path = format!("{path}(tag {})", t.tag);
                        let data_start = container_data_start(span.end, inner_span.end);
                        let abs_span = compose_span(data_start, inner_span);
                        self.match_type(&inner_item, inner, &inner_path, abs_span);
                    }
                    Err(e) => {
                        self.mismatch(path, "tagged item", format!("CBOR decode error: {e:?}"))
                    }
                }
            }
            _ => self.mismatch(path, "tagged item", item_description(item)),
        }
    }

    // ── Major type matching ─────────────────────────────────────────────

    fn match_major_type(
        &mut self,
        item: &Item<'_>,
        major: u8,
        ai: &Option<HeadNumber>,
        path: &str,
    ) {
        let item_major = item_major_type(item);
        if item_major != major {
            self.mismatch(
                path,
                format!("major type {major}"),
                format!("major type {item_major}"),
            );
            return;
        }
        // If an additional-info value is specified, check it.
        if let Some(HeadNumber::Literal(n)) = ai {
            let item_ai = item_ai_value(item);
            if let Some(ai_val) = item_ai
                && ai_val != *n
            {
                self.mismatch(path, format!("#{major}.{n}"), format!("#{major}.{ai_val}"));
            }
        }
    }

    // ── Enum group matching ─────────────────────────────────────────────

    /// `&( group )` — the inline form of RFC 8610 §2.2.2.2's enumeration.
    fn match_enum_group(&mut self, item: &Item<'_>, group: &Group, path: &str, span: CborSpan) {
        let mut visited = HashSet::new();
        if !self.enum_member_matches(item, group, path, span, &mut visited) {
            self.mismatch(path, "enum member", item_description(item));
        }
    }

    /// `& groupname` — the named form of the same enumeration.
    ///
    /// Both forms denote "any value that is within the set of values that the
    /// values of the group given can take", so both end up in
    /// [`Self::enum_member_matches`] and there is one reading of §2.2.2.2
    /// rather than two.
    ///
    /// The depth guard is here and not in the walk below because the recursion
    /// that needs bounding leaves this module and comes back: `b = (x: &b)`
    /// reaches the inner `&b` through [`Self::match_type`], so a counter local
    /// to the walk would be reset on the way round.
    fn match_enum_ref(&mut self, item: &Item<'_>, name: &str, path: &str, span: CborSpan) {
        if self.depth >= MAX_MATCH_DEPTH {
            self.mismatch(
                path,
                format!("`&{name}`"),
                "schema nesting too deep".to_string(),
            );
            return;
        }

        let Some(group) = self.enum_group_of_name(name) else {
            // Either the name is not a group rule — `&` applies to a group,
            // and a type rule is not one — or it is an unplugged §3.9 socket,
            // which is "an empty group choice". Both enumerate no values, so
            // no value matches.
            self.mismatch(
                path,
                format!("a value of group `{name}`"),
                item_description(item),
            );
            return;
        };

        self.depth += 1;
        let matched = {
            let mut visited = HashSet::from([name.to_string()]);
            self.enum_member_matches(item, &group, path, span, &mut visited)
        };
        self.depth -= 1;

        if !matched {
            self.mismatch(path, "enum member", item_description(item));
        }
    }

    /// The group a name denotes as an enumeration, or `None` if it denotes no
    /// group at all.
    ///
    /// Every rule of that name contributes, because §3.9's `//=` builds one
    /// group out of several statements; and every *choice* of each of them
    /// does, because `&b` with `b = (1 // 2)` enumerates both arms. Taking
    /// only the first choice was D10, and this is not the place to bring it
    /// back.
    fn enum_group_of_name(&self, name: &str) -> Option<Group> {
        let mut choices: Vec<GrpChoice> = Vec::new();
        let mut span: Option<Span> = None;

        for rule in self.find_rules(name) {
            if let RuleBody::Group(grp_ent) = &rule.body
                && let GrpEntBody::InlineGroup(g) = &grp_ent.entry
            {
                span.get_or_insert_with(|| g.span.clone());
                choices.extend(g.choices.iter().cloned());
            }
        }

        Some(Group {
            choices,
            span: span?,
        })
    }

    /// Whether `item` is one of the values the group's entries can take.
    ///
    /// §2.2.2.2 enumerates *values*, so the keys and the occurrence indicators
    /// are documentary here: `&basecolors` over `(black: 0, red: 1)` is the
    /// choice `0 / 1` and the names are for the reader. A nested group
    /// contributes its values too — §2.2.2.2's own `extended-color = &(
    /// basecolors, orange: 8, ... )` is written that way — so an inline group
    /// and a group reference are both descended into.
    ///
    /// `visited` stops a group that reaches itself by name from doing so
    /// twice. A second visit could only offer the values the first already
    /// tried against this same item, so skipping it loses nothing.
    fn enum_member_matches(
        &mut self,
        item: &Item<'_>,
        group: &Group,
        path: &str,
        span: CborSpan,
        visited: &mut HashSet<String>,
    ) -> bool {
        for choice in &group.choices {
            for entry in &choice.entries {
                match &entry.entry {
                    GrpEntBody::Type(t) => {
                        // A keyless bare name that resolves to a group rule is
                        // a group inclusion, not a member: the grammar's `type`
                        // alternative preempts `groupname`, so `basecolors,`
                        // arrives here rather than in the arm below. Same
                        // disambiguation as `ast::resolve_map_group`.
                        if entry.key.is_none()
                            && let Some(name) = bare_typename(t)
                            && let Some(g) = self.enum_group_of_name(name)
                        {
                            if visited.insert(name.to_string())
                                && self.enum_member_matches(item, &g, path, span, visited)
                            {
                                return true;
                            }
                            continue;
                        }

                        let before = self.mismatches.len();
                        self.match_type(item, t, path, span);
                        if self.mismatches.len() == before {
                            return true; // Matched one member
                        }
                        self.mismatches.truncate(before);
                    }
                    GrpEntBody::InlineGroup(g) => {
                        if self.enum_member_matches(item, g, path, span, visited) {
                            return true;
                        }
                    }
                    GrpEntBody::GroupRef {
                        name, args: None, ..
                    } => {
                        if !visited.insert(name.clone()) {
                            continue;
                        }
                        if let Some(g) = self.enum_group_of_name(name)
                            && self.enum_member_matches(item, &g, path, span, visited)
                        {
                            return true;
                        }
                    }
                    // A generic group reference, left alone as above.
                    GrpEntBody::GroupRef { .. } => {}
                }
            }
        }
        false
    }

    // ── Constraint checking ─────────────────────────────────────────────

    fn check_constraint(
        &mut self,
        item: &Item<'_>,
        constraint: &Constraint,
        path: &str,
        span: CborSpan,
    ) {
        let target_val = match &constraint.target {
            Type2::Value(v) => Some(v.clone()),
            _ => None,
        };

        match &constraint.op {
            ConstraintOp::RangeInclusive | ConstraintOp::RangeExclusive => {
                let inclusive = constraint.op == ConstraintOp::RangeInclusive;
                if let Some(target) = target_val {
                    self.check_range(item, &target, inclusive, path);
                }
            }
            ConstraintOp::Control(op) => match op.as_str() {
                "size" => match &constraint.target {
                    Type2::Value(Value::Int(n)) => {
                        self.check_size(item, *n as u64, path);
                    }
                    Type2::ParenType(inner_type) => {
                        if let Some(t1) = inner_type.choices.first()
                            && let Some(range_constraint) = &t1.constraint
                            && matches!(
                                range_constraint.op,
                                ConstraintOp::RangeInclusive | ConstraintOp::RangeExclusive
                            )
                        {
                            let inclusive = range_constraint.op == ConstraintOp::RangeInclusive;
                            let lo = self.resolve_type2_as_num(&t1.base, 0);
                            let hi = self.resolve_type2_as_num(&range_constraint.target, 0);
                            self.check_size_range(item, lo, hi, inclusive, path);
                        }
                    }
                    _ => {}
                },
                "eq" => {
                    if let Some(v) = target_val {
                        self.match_value_literal(item, &v, path);
                    }
                }
                "ne" => {
                    if let Some(v) = target_val {
                        let before = self.mismatches.len();
                        self.match_value_literal(item, &v, path);
                        if self.mismatches.len() == before {
                            // Matched — but .ne means it should NOT match
                            self.mismatch(
                                path,
                                format!(".ne {}", value_description(&v)),
                                item_description(item),
                            );
                        } else {
                            // Did not match — good, .ne is satisfied
                            self.mismatches.truncate(before);
                        }
                    }
                }
                "default" => {
                    // RFC 8610 §3.8.6: `.default` implies an `.ne` against
                    // the default value — a conformant sender omits the key
                    // rather than sending it explicitly equal to the
                    // default, so an exact match here is a mismatch.
                    if let Some(v) = target_val {
                        let before = self.mismatches.len();
                        self.match_value_literal(item, &v, path);
                        if self.mismatches.len() == before {
                            self.mismatch(
                                path,
                                format!(
                                    ".default {} (value must be omitted, not sent)",
                                    value_description(&v)
                                ),
                                item_description(item),
                            );
                        } else {
                            self.mismatches.truncate(before);
                        }
                    }
                }
                "lt" | "le" | "gt" | "ge" => {
                    if let Some(target) = target_val {
                        self.check_comparison(item, op, &target, path);
                    }
                }
                "cbor" => self.check_cbor_control(item, constraint, path, span),
                "cborseq" => self.check_cborseq_control(item, constraint, path, span),
                "and" | "within" => {
                    self.match_type2(item, &constraint.target, path, span);
                }
                "bits" => self.check_bits_control(item, &constraint.target, path, span),
                _ => {
                    // Unsupported control operator — skip
                }
            },
        }
    }

    /// `.cbor`: the byte string carries a single CBOR-encoded data item that
    /// must match the controller type (RFC 8610 §3.8.4, "bytes .cbor type1").
    fn check_cbor_control(
        &mut self,
        item: &Item<'_>,
        constraint: &Constraint,
        path: &str,
        span: CborSpan,
    ) {
        let bytes = match item {
            Item::Bytes(b) => *b,
            _ => {
                self.mismatch(path, ".cbor (byte string)", item_description(item));
                return;
            }
        };
        match Decoder::new(bytes).decode() {
            Ok(inner) => {
                let inner_path = format!("{path}/.cbor");
                self.match_type2(&inner, &constraint.target, &inner_path, span);
            }
            Err(e) => {
                self.mismatch(
                    path,
                    ".cbor (valid CBOR data item)",
                    format!("CBOR decode error: {e:?}"),
                );
            }
        }
    }

    /// `.cborseq`: the byte string carries a sequence of CBOR-encoded data
    /// items which, taken together as an array, must match the controller
    /// type (RFC 8610 §3.8.4, "bytes .cborseq type2"). The RFC suggests
    /// implementing this by wrapping the byte string in an indefinite-length
    /// array (`0x9f`..`0xff`) and decoding that as an array; `tps_minicbor`
    /// does not support indefinite-length items at all (by design — see its
    /// CLAUDE.md), so instead we count the top-level items in a first pass
    /// and prepend a definite-length array header, which decodes to the same
    /// logical array (CDDL does not distinguish definite- from
    /// indefinite-length encoding when matching against a schema).
    fn check_cborseq_control(
        &mut self,
        item: &Item<'_>,
        constraint: &Constraint,
        path: &str,
        span: CborSpan,
    ) {
        let bytes = match item {
            Item::Bytes(b) => *b,
            _ => {
                self.mismatch(path, ".cborseq (byte string)", item_description(item));
                return;
            }
        };

        let mut counter = Decoder::new(bytes);
        let mut count: u64 = 0;
        while counter.pos() < bytes.len() {
            if let Err(e) = counter.next() {
                self.mismatch(
                    path,
                    ".cborseq (sequence of valid CBOR data items)",
                    format!("CBOR decode error at element {count}: {e:?}"),
                );
                return;
            }
            count += 1;
        }

        let mut synthetic = encode_array_header(count);
        synthetic.extend_from_slice(bytes);
        match Decoder::new(&synthetic).decode() {
            Ok(array_item) => {
                let inner_path = format!("{path}/.cborseq");
                self.match_type2(&array_item, &constraint.target, &inner_path, span);
            }
            Err(e) => {
                self.mismatch(
                    path,
                    ".cborseq (sequence reassembled as an array)",
                    format!("CBOR decode error: {e:?}"),
                );
            }
        }
    }

    /// Upper-bound-only range check.
    ///
    /// [`Self::match_type1`] intercepts every range constraint before
    /// [`Self::check_constraint`] can reach this, so the arm that calls it is
    /// defensive rather than live. It discriminates the numeric class on the
    /// same §2.2.2.1 reading as [`Self::check_full_range`] so that reaching it
    /// could not reintroduce the defect.
    fn check_range(&mut self, item: &Item<'_>, upper: &Value, inclusive: bool, path: &str) {
        let (Some(v), Some(hi)) = (item_as_num(item), value_as_num(upper)) else {
            return;
        };
        let op = if inclusive { ".." } else { "..." };
        let ok = match v.cmp_in_class(hi) {
            Some(Ordering::Less) => true,
            Some(Ordering::Equal) => inclusive,
            // Greater, a different numeric class, or an unordered pair.
            _ => false,
        };
        if !ok {
            self.mismatch(
                path,
                format!("{op} {}", value_description(upper)),
                format!("{v}"),
            );
        }
    }

    /// `.bits`: on a byte string, only bit positions named by the controller
    /// type may be set; on an unsigned integer, every set bit's position
    /// must be named by the controller type (RFC 8610 §3.8.2). Bit `n` is
    /// set in a byte string `str` when `(str[n >> 3] & (1 << (n & 7))) != 0`.
    fn check_bits_control(
        &mut self,
        item: &Item<'_>,
        controller: &Type2,
        path: &str,
        span: CborSpan,
    ) {
        let bit_is_set = |n: u64| -> bool {
            match item {
                Item::Bytes(bytes) => bytes
                    .get((n >> 3) as usize)
                    .is_some_and(|b| b & (1 << (n & 7)) != 0),
                Item::Unsigned(i) => i & (1u64 << n) != 0,
                _ => false,
            }
        };
        let bit_count = match item {
            Item::Bytes(bytes) => bytes.len() as u64 * 8,
            Item::Unsigned(_) => 64,
            _ => {
                self.mismatch(path, ".bits (byte string or uint)", item_description(item));
                return;
            }
        };
        for n in 0..bit_count {
            if bit_is_set(n) && !self.bit_position_allowed(n, controller, span) {
                self.mismatch(
                    path,
                    format!(".bits {}", type2_description(controller)),
                    format!("bit {n} set"),
                );
                return;
            }
        }
    }

    /// Whether bit position `n` satisfies the `.bits` controller type.
    fn bit_position_allowed(&mut self, n: u64, controller: &Type2, span: CborSpan) -> bool {
        let candidate = Item::Unsigned(n);
        let before = self.mismatches.len();
        self.match_type2(&candidate, controller, "", span);
        let allowed = self.mismatches.len() == before;
        self.mismatches.truncate(before);
        allowed
    }

    /// Check a full range constraint: lower_type2 op upper_type2.
    ///
    /// RFC 8610 §2.2.2.1 allows ranges "between integers (matching integer
    /// values) or between floating-point values (matching floating-point
    /// values)", and gives `BAD-range1 = 0..10.0` as "NOT DEFINED". The
    /// bounds' numeric class is therefore part of the type and the range
    /// admits data items of that class only: `0..10` does not match an item
    /// encoded as a float and `0.0..2.0` does not match an integer, however
    /// the magnitudes compare.
    fn check_full_range(
        &mut self,
        item: &Item<'_>,
        lower_t2: &Type2,
        constraint: &Constraint,
        path: &str,
    ) {
        let inclusive = constraint.op == ConstraintOp::RangeInclusive;
        let op_str = if inclusive { ".." } else { "..." };

        let lower = self.resolve_type2_as_num(lower_t2, 0);
        let upper = self.resolve_type2_as_num(&constraint.target, 0);

        // Mixed-class bounds are not a defined type, so there is no
        // comparison to invent for one and nothing can match.
        // `ir::interp::range` answers the same way; diagnosing the schema
        // itself would belong in `validator`, not in a matching verdict.
        if let (Some(lo), Some(hi)) = (lower, upper)
            && lo.is_int() != hi.is_int()
        {
            self.mismatch(
                path,
                format!("{lo}{op_str}{hi} (RFC 8610 §2.2.2.1: not a defined type)"),
                item_description(item),
            );
            return;
        }

        // The item must be a number at all.
        let Some(v) = item_as_num(item) else {
            self.mismatch(path, "numeric type for range", item_description(item));
            return;
        };

        // A bound that does not resolve is left unchecked, as it was before;
        // the class comes from whichever bound did resolve, and with neither
        // there is nothing left to check.
        let Some(bound) = lower.or(upper) else {
            return;
        };
        if v.is_int() != bound.is_int() {
            let lo_str = lower.map_or(String::new(), |lo| lo.to_string());
            let hi_str = upper.map_or(String::new(), |hi| hi.to_string());
            let admits = if bound.is_int() {
                "integers only"
            } else {
                "floating-point values only"
            };
            self.mismatch(
                path,
                format!("{lo_str}{op_str}{hi_str} ({admits})"),
                item_description(item),
            );
            return;
        }

        // Same class: compare within it. Integers compare as `i128`, so the
        // top of a 64-bit-wide range is decided by value rather than by `f64`
        // rounding — `9223372036854775806` is inside `0...9223372036854775807`
        // even though both round to the same `f64`.
        if let Some(lo) = lower
            && v.cmp_in_class(lo) == Some(Ordering::Less)
        {
            self.mismatch(path, format!("{lo}{op_str}"), format!("{v}"));
            return;
        }
        if let Some(hi) = upper {
            let ok = match v.cmp_in_class(hi) {
                Some(Ordering::Less) => true,
                Some(Ordering::Equal) => inclusive,
                // Greater, or an unordered pair: a NaN is in no range.
                _ => false,
            };
            if !ok {
                let lo_str = lower.map_or(String::new(), |lo| lo.to_string());
                self.mismatch(path, format!("{lo_str}{op_str}{hi}"), format!("{v}"));
            }
        }
    }

    /// `.size N` (RFC 8610 §3.8.1).
    ///
    /// Two unrelated controls share the spelling. On a string it is a length:
    /// the control "directly controls the number of bytes in the string". On an
    /// unsigned integer it is a *value* range -- "`uint .size N` is equivalent
    /// to `0...BYTES_N`, where BYTES_N == 256**N" -- and the section is
    /// explicit that this "is not a representation constraint", so how many
    /// bytes the encoder actually used does not enter into it.
    ///
    /// §3.8.1 defines the control for text strings, byte strings and unsigned
    /// integers, and for nothing else. An array or a map is therefore left
    /// alone rather than having its element count checked: `[int] .size 1` is a
    /// schema RFC 8610 does not define, and answering it would be inventing a
    /// reading. `ir::interp::size` leaves it alone for the same reason.
    fn check_size(&mut self, item: &Item<'_>, expected: u64, path: &str) {
        if matches!(item, Item::Unsigned(_) | Item::Negative(_)) {
            self.check_integer_size(item, expected, path);
            return;
        }
        if let Some(l) = string_len(item)
            && l != expected
        {
            self.mismatch(path, format!(".size {expected}"), format!(".size {l}"));
        }
    }

    /// `uint .size N` read as §3.8.1's value range `0...256**N`.
    fn check_integer_size(&mut self, item: &Item<'_>, max_bytes: u64, path: &str) {
        let Some(Num::Int(v)) = item_as_num(item) else {
            return;
        };
        if v < 0 {
            // §3.8.1 states the equivalence for unsigned integers only, and
            // `0...BYTES_N` excludes every negative value anyway.
            self.mismatch(
                path,
                format!("uint .size {max_bytes}"),
                item_description(item),
            );
            return;
        }
        // A CBOR integer head carries at most eight bytes, so `0...256**8`
        // already admits every `Item::Unsigned` and a wider byte count is
        // vacuously satisfied. Returning early also keeps the shift below
        // inside `i128`.
        if max_bytes >= 8 {
            return;
        }
        let limit = 1i128 << (8 * max_bytes as u32);
        if v >= limit {
            self.mismatch(
                path,
                format!(".size {max_bytes} (0...{limit})"),
                item_description(item),
            );
        }
    }

    /// `.size (lo..hi)`, the range form.
    fn check_size_range(
        &mut self,
        item: &Item<'_>,
        lo: Option<Num>,
        hi: Option<Num>,
        inclusive: bool,
        path: &str,
    ) {
        if matches!(item, Item::Unsigned(_) | Item::Negative(_)) {
            // On an integer target each byte count in the range denotes a value
            // range of its own and the item need only fit one of them, so the
            // widest decides: `uint .size (1..3)` is `0...256**3`. The lower
            // bound contributes nothing, every `0...256**N` containing 0.
            if let Some(Num::Int(hi)) = hi
                && let Ok(max_bytes) = u64::try_from(hi - i128::from(!inclusive))
            {
                self.check_integer_size(item, max_bytes, path);
            }
            return;
        }

        // A bound on a string is a length, not a value, so its numeric class
        // carries no meaning and `f64` is enough: an encoded length cannot
        // reach the magnitudes where that rounds.
        let Some(l) = string_len(item) else {
            return;
        };
        let l = l as f64;
        if let Some(lo) = lo.map(Num::as_f64)
            && l < lo
        {
            self.mismatch(path, format!(".size >= {lo}"), format!(".size {l}"));
        }
        if let Some(hi) = hi.map(Num::as_f64) {
            let ok = if inclusive { l <= hi } else { l < hi };
            if !ok {
                self.mismatch(path, format!(".size <= {hi}"), format!(".size {l}"));
            }
        }
    }

    fn check_comparison(&mut self, item: &Item<'_>, op: &str, target: &Value, path: &str) {
        let item_num = item_as_f64(item);
        let target_num = value_as_f64(target);
        if let (Some(v), Some(t)) = (item_num, target_num) {
            let ok = match op {
                "lt" => v < t,
                "le" => v <= t,
                "gt" => v > t,
                "ge" => v >= t,
                _ => true,
            };
            if !ok {
                self.mismatch(
                    path,
                    format!(".{op} {}", value_description(target)),
                    format!("{v}"),
                );
            }
        }
    }

    // ── Array group matching ────────────────────────────────────────────

    fn match_array_group(&mut self, item: &Item<'_>, group: &Group, path: &str, span: CborSpan) {
        let items: Vec<(Item<'_>, CborSpan)> = match item {
            Item::Array(a) => {
                let relative: Vec<(Item<'_>, Range<usize>)> =
                    match a.iter_with_span().collect::<Result<Vec<_>, DecodeError>>() {
                        Ok(v) => v,
                        Err(e) => {
                            self.mismatch(path, "array", format!("CBOR decode error: {e:?}"));
                            return;
                        }
                    };
                let data_start = relative
                    .last()
                    .map(|(_, r)| container_data_start(span.end, r.end))
                    .unwrap_or(span.end);
                relative
                    .into_iter()
                    .map(|(it, rel)| (it, compose_span(data_start, rel)))
                    .collect()
            }
            _ => {
                self.mismatch(path, "array", item_description(item));
                return;
            }
        };

        // Try each group choice; succeed at first that matches.
        for choice in &group.choices {
            let before = self.mismatches.len();
            if self.try_match_array_choice(&items, choice, path) {
                self.mismatches.truncate(before);
                return;
            }
            self.mismatches.truncate(before);
        }
        self.mismatch(
            path,
            "array matching schema",
            format!("array of {} items", items.len()),
        );
    }

    /// Returns true if the array items fully match the group choice.
    ///
    /// Resolving group inclusions (entries with no member key, e.g. a bare
    /// `Headers` referencing `Headers = ( protected: ..., unprotected: ... )`)
    /// is what lets a named group spliced into an array be matched positionally
    /// against its own entries rather than as a single item.
    fn try_match_array_choice(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        choice: &GrpChoice,
        path: &str,
    ) -> bool {
        let nodes = resolve_array_group(self.cddl, &choice.entries);
        self.try_match_array_entries(items, &nodes, path)
    }

    /// Returns true if the array items fully match one resolved group.
    fn try_match_array_entries(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        nodes: &[GroupNode],
        path: &str,
    ) -> bool {
        let before = self.mismatches.len();
        let Some(pos) = self.match_array_nodes(items, nodes, path, 0) else {
            return false;
        };

        // All entries consumed — check no items remain.
        if pos != items.len() {
            self.mismatch(
                path,
                format!("array of {pos} items"),
                format!("array of {} items", items.len()),
            );
            return self.mismatches.len() == before;
        }

        self.mismatches.len() == before
    }

    /// Match `nodes` in order against the items from `pos` on, returning the
    /// position reached, or `None` if some node could not meet its minimum
    /// occurrence.
    ///
    /// Greedy and committed, which is `semantics::SEMANTICS`'s `occurrences`
    /// policy: a node consumes as many items as it can and the count is never
    /// retried lower. What recursion adds is the group as a *unit* — an
    /// occurrence on a group repeats the whole group (RFC 8610 §3.2) and each
    /// repetition picks its own arm of the group's choice (§2.2.2.2).
    fn match_array_nodes(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        nodes: &[GroupNode],
        path: &str,
        mut pos: usize,
    ) -> Option<usize> {
        for node in nodes {
            match node {
                GroupNode::Entry(entry) => {
                    pos = self.match_array_entry(items, entry, path, pos)?;
                }
                GroupNode::Group { occur, arms } => {
                    pos = self.match_array_repetitions(items, occur.as_ref(), arms, path, pos)?;
                }
            }
        }
        Some(pos)
    }

    /// Match one entry's occurrence run against the items from `pos` on.
    fn match_array_entry(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        entry: &GrpEnt,
        path: &str,
        mut pos: usize,
    ) -> Option<usize> {
        if matches!(entry.entry, GrpEntBody::InlineGroup(_)) {
            // A *keyed* entry whose body is an inline group, which is the only
            // way one reaches here now that a keyless one is a `GroupNode`.
            // There is nothing an array element can be matched against.
            return Some(pos);
        }

        let (min, max) = occur_bounds(entry.occur.as_ref());
        let mut count = 0u64;

        while max.is_none_or(|m| count < m) {
            if pos >= items.len() {
                break;
            }
            let item_path = format!("{path}[{pos}]");
            let save = self.mismatches.len();
            let (item, item_span) = &items[pos];
            self.match_grp_entry_as_type(item, &entry.entry, &item_path, *item_span);
            if self.mismatches.len() > save {
                self.mismatches.truncate(save);
                break; // Item didn't match — stop consuming
            }
            pos += 1;
            count += 1;
        }

        (count >= min).then_some(pos)
    }

    /// Match an occurrence indicator written on a whole group: zero or more
    /// complete repetitions of it, each free to take a different arm.
    fn match_array_repetitions(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        occur: Option<&Occur>,
        arms: &[Vec<GroupNode>],
        path: &str,
        mut pos: usize,
    ) -> Option<usize> {
        let (min, max) = occur_bounds(occur);
        let mut count = 0u64;

        while max.is_none_or(|m| count < m) {
            let Some(next) = self.match_array_arms(items, arms, path, pos) else {
                break;
            };
            count += 1;
            if next == pos {
                // A repetition that consumed nothing — `* ( ? int )` against an
                // item that is not an `int`, say. It would succeed identically
                // for ever, so every count the indicator permits is reachable
                // and the minimum is met; looping again would not terminate.
                count = count.max(min);
                break;
            }
            pos = next;
        }

        (count >= min).then_some(pos)
    }

    /// Match one repetition of a group: the arms in order, first that matches.
    fn match_array_arms(
        &mut self,
        items: &[(Item<'_>, CborSpan)],
        arms: &[Vec<GroupNode>],
        path: &str,
        pos: usize,
    ) -> Option<usize> {
        for arm in arms {
            let save = self.mismatches.len();
            match self.match_array_nodes(items, arm, path, pos) {
                Some(next) if self.mismatches.len() == save => return Some(next),
                _ => self.mismatches.truncate(save),
            }
        }
        None
    }

    fn match_grp_entry_as_type(
        &mut self,
        item: &Item<'_>,
        body: &GrpEntBody,
        path: &str,
        span: CborSpan,
    ) {
        match body {
            GrpEntBody::Type(t) => self.match_type(item, t, path, span),
            GrpEntBody::GroupRef { name, args, .. } => {
                if args.is_some() {
                    return;
                }
                self.match_rule_name(item, name, path, span);
            }
            GrpEntBody::InlineGroup(_) => {} // Not supported in array context
        }
    }

    // ── Map group matching ──────────────────────────────────────────────

    fn match_map_group(&mut self, item: &Item<'_>, group: &Group, path: &str, span: CborSpan) {
        type SpannedEntry<'a> = ((Item<'a>, Range<usize>), (Item<'a>, Range<usize>));
        let pairs: Vec<MapPair<'_>> = match item {
            Item::Map(m) => {
                let relative: Vec<SpannedEntry<'_>> =
                    match m.iter_with_span().collect::<Result<Vec<_>, DecodeError>>() {
                        Ok(v) => v,
                        Err(e) => {
                            self.mismatch(path, "map", format!("CBOR decode error: {e:?}"));
                            return;
                        }
                    };
                let data_start = relative
                    .last()
                    .map(|(_, (_, vrel))| container_data_start(span.end, vrel.end))
                    .unwrap_or(span.end);
                relative
                    .into_iter()
                    .map(|((k, krel), (v, vrel))| MapPair {
                        key: k,
                        key_span: compose_span(data_start, krel),
                        value: v,
                        value_span: compose_span(data_start, vrel),
                    })
                    .collect()
            }
            _ => {
                self.mismatch(path, "map", item_description(item));
                return;
            }
        };

        // Try each group choice.
        for choice in &group.choices {
            let before = self.mismatches.len();
            if self.try_match_map_choice(&pairs, choice, path) {
                self.mismatches.truncate(before);
                return;
            }
            self.mismatches.truncate(before);
        }
        self.mismatch(
            path,
            "map matching schema",
            format!("map of {} keys", pairs.len()),
        );
    }

    /// Returns true if the map's pairs fully match the group choice.
    fn try_match_map_choice(
        &mut self,
        pairs: &[MapPair<'_>],
        choice: &GrpChoice,
        path: &str,
    ) -> bool {
        let nodes = resolve_map_group(self.cddl, &choice.entries);
        self.try_match_map_entries(pairs, &nodes, path)
    }

    /// Returns true if the map's pairs fully match one resolved group.
    fn try_match_map_entries(
        &mut self,
        pairs: &[MapPair<'_>],
        nodes: &[GroupNode],
        path: &str,
    ) -> bool {
        let before = self.mismatches.len();
        let mut claims = MapClaims::new(pairs.len());

        if !self.match_map_nodes(pairs, nodes, path, &mut claims) {
            return false;
        }
        let MapClaims {
            consumed,
            mut pending_mismatch,
        } = claims;

        // Check for unclaimed pairs. RFC 8610 Appendix C matches a map when
        // "the key/value pairs of which can be ordered in such a way that the
        // resulting sequence matches the group expression" — *all* of them, so
        // a pair no entry accounts for means no ordering matches and the map
        // does not match. A repeating catch-all entry (`* type => type`) covers
        // the keys its own key type accepts and no others; the entry loop above
        // has already offered it every one of them, since an unbounded entry
        // has no `max` to break on and so sees every still-unconsumed pair.
        // A pair reaching this sweep is therefore one that either no entry's
        // key matched at all, or whose value failed a cut-free entry whose key
        // did match (already recorded in `pending_mismatch`); a cut entry's
        // key match takes the pair out of the pool above and reports there.
        for (idx, consumed) in consumed.iter().enumerate() {
            if *consumed {
                continue;
            }
            if let Some(failure) = pending_mismatch[idx].take() {
                self.mismatches.extend(failure);
            } else {
                let key_desc = item_description(&pairs[idx].key);
                self.mismatch(
                    path,
                    "a group entry accepting every key".to_string(),
                    format!("key {key_desc} accepted by no entry"),
                );
            }
        }

        self.mismatches.len() == before
    }

    /// Match `nodes` in order against the map's pairs, claiming into `claims`.
    ///
    /// Returns whether every node met its minimum occurrence. A pair the group
    /// does not account for is not detected here but by the unclaimed sweep in
    /// [`Self::try_match_map_entries`], once the whole group has had its turn.
    fn match_map_nodes(
        &mut self,
        pairs: &[MapPair<'_>],
        nodes: &[GroupNode],
        path: &str,
        claims: &mut MapClaims,
    ) -> bool {
        for node in nodes {
            let matched = match node {
                GroupNode::Entry(entry) => self.match_map_entry(pairs, entry, path, claims),
                GroupNode::Group { occur, arms } => {
                    self.match_map_repetitions(pairs, occur.as_ref(), arms, path, claims)
                }
            };
            if !matched {
                return false;
            }
        }
        true
    }

    /// Match one entry's occurrence run against the still-unclaimed pairs.
    ///
    /// The pass is forward and committed, which is `semantics::SEMANTICS`'s
    /// `map_entries` policy: the entry claims every unclaimed pair its key
    /// accepts, up to its maximum, and a pair once claimed is never reassigned.
    fn match_map_entry(
        &mut self,
        pairs: &[MapPair<'_>],
        entry: &GrpEnt,
        path: &str,
        claims: &mut MapClaims,
    ) -> bool {
        let (min, max) = occur_bounds(entry.occur.as_ref());
        let mut count = 0u64;
        // RFC 8610 §3.5.4: a cut commits the pair to the entry whose key
        // matched, so "other potential matches for the key of the member
        // that occur in later entries in the group of the map are no
        // longer allowed [...] this rule applies, independently of whether
        // the value matches as well, so when it does not, the entire map
        // fails to match". The same section defines the `:` shortcut to
        // "include the cut semantics", so a bareword or literal key is cut
        // by construction and only the `=>` form is cut-free unless `^` is
        // written.
        let cut = match &entry.key {
            Some(MemberKey::Type { cut, .. }) => *cut,
            Some(MemberKey::Bareword { .. } | MemberKey::Value { .. }) => true,
            None => false,
        };

        for (idx, pair) in pairs.iter().enumerate() {
            if claims.consumed[idx] {
                continue;
            }
            if max.is_some_and(|m| count >= m) {
                break;
            }

            let key_matches = match &entry.key {
                None => false,
                Some(mk) => self.key_matches(&pair.key, mk, pair.key_span),
            };
            if !key_matches {
                continue;
            }

            let val_path = format!("{path}.{}", member_key_description(entry.key.as_ref()));
            let save = self.mismatches.len();
            self.match_grp_entry_as_type(&pair.value, &entry.entry, &val_path, pair.value_span);
            if self.mismatches.len() > save {
                let failure = self.mismatches.split_off(save);
                if cut {
                    // The key matched, so the pair is locked in here and
                    // no later entry may rescue it: the failure is real,
                    // not pending. Taking the pair out of the pool is what
                    // enforces that, and it also stops the unclaimed-key
                    // sweep reporting the same pair a second time.
                    // `count` is deliberately not incremented — the entry
                    // did not match an occurrence, it only claimed a key.
                    self.mismatches.extend(failure);
                    claims.consumed[idx] = true;
                    continue;
                }
                claims.pending_mismatch[idx].get_or_insert(failure);
                continue;
            }

            claims.consumed[idx] = true;
            count += 1;
        }

        count >= min
    }

    /// Match an occurrence indicator written on a whole group spliced into a
    /// map: zero or more complete repetitions of it, each free to take a
    /// different arm.
    ///
    /// This is what `{ 0 => int, * $$ext }` with two `//=` plugs needs. RFC 8610
    /// §3.9 makes the plugs a group choice and §3.2 makes `*` a count of
    /// complete repetitions, so one plug, the other, or one of each all match,
    /// and *half* of either does not. Flattening the plugs into the enclosing
    /// entry list could express at most two of those three.
    fn match_map_repetitions(
        &mut self,
        pairs: &[MapPair<'_>],
        occur: Option<&Occur>,
        arms: &[Vec<GroupNode>],
        path: &str,
        claims: &mut MapClaims,
    ) -> bool {
        let (min, max) = occur_bounds(occur);
        let mut count = 0u64;

        while max.is_none_or(|m| count < m) {
            let claimed_before = claims.consumed.iter().filter(|c| **c).count();
            if !self.match_map_arms(pairs, arms, path, claims) {
                break;
            }
            count += 1;
            if claims.consumed.iter().filter(|c| **c).count() == claimed_before {
                // A repetition that claimed no pair would succeed identically
                // for ever: every count the indicator permits is reachable, so
                // the minimum is met, and looping again would not terminate.
                count = count.max(min);
                break;
            }
        }

        count >= min
    }

    /// Match one repetition of a group against the map: the arms in order,
    /// first that matches.
    ///
    /// Each arm is tried against a copy of the claims and committed only if the
    /// whole arm matched, so an arm that claims two pairs and then fails on a
    /// third gives both back. That all-or-nothing rollback is what makes a
    /// repetition a unit; without it `? g` with `g = (1 => int, 2 => int)`
    /// would keep key 1 and accept half a group.
    fn match_map_arms(
        &mut self,
        pairs: &[MapPair<'_>],
        arms: &[Vec<GroupNode>],
        path: &str,
        claims: &mut MapClaims,
    ) -> bool {
        for arm in arms {
            let save = self.mismatches.len();
            let mut trial = claims.clone();
            if self.match_map_nodes(pairs, arm, path, &mut trial) && self.mismatches.len() == save {
                *claims = trial;
                return true;
            }
            self.mismatches.truncate(save);
        }
        false
    }

    fn key_matches(&mut self, item: &Item<'_>, mk: &MemberKey, span: CborSpan) -> bool {
        match mk {
            MemberKey::Bareword { name, .. } => {
                matches!(item, Item::Text(t) if *t == name.as_str())
            }
            MemberKey::Value { key, .. } => {
                let before = self.mismatches.len();
                let trace_before = self.trace.as_ref().map(|t| t.len());
                self.match_value_literal(item, key, "__key__");
                let matched = self.mismatches.len() == before;
                self.mismatches.truncate(before);
                if let (Some(trace), Some(n)) = (self.trace.as_mut(), trace_before) {
                    trace.truncate(n);
                }
                matched
            }
            MemberKey::Type { key, .. } => {
                let before = self.mismatches.len();
                let trace_before = self.trace.as_ref().map(|t| t.len());
                // This is a probe: its mismatches, and any trace events pushed
                // by nested rule lookups, are always truncated below. The span
                // is still the key's own, because `in_progress` is keyed on it
                // — a placeholder would make two different keys look like the
                // same position and a recursive rule reached through a key
                // would report a cycle that is not there.
                self.match_type1(item, key, "__key__", span);
                let matched = self.mismatches.len() == before;
                self.mismatches.truncate(before);
                if let (Some(trace), Some(n)) = (self.trace.as_mut(), trace_before) {
                    trace.truncate(n);
                }
                matched
            }
        }
    }
}

// ─── Helpers ───────────────────────────────────────────────────────────────

/// Absolute byte offset at which a container's `data` sub-slice (as used by
/// `iter_with_span`/`item_with_span`) begins.
///
/// A container item's `data` sub-slice holds exactly its contents with no
/// header and no trailing bytes, and its end coincides with the end of the
/// container item's own absolute span (`container_end`). So once we know
/// the relative end offset of the *last* thing decoded from that sub-slice
/// (which — because containers are packed tightly, with nothing left over
/// — equals the sub-slice's total length), `container_end - last_relative_end`
/// is exactly where the sub-slice starts in the original buffer.
fn container_data_start(container_end: usize, last_relative_end: usize) -> usize {
    container_end - last_relative_end
}

/// Compose a byte range relative to a container's `data` sub-slice with
/// that sub-slice's absolute start offset (from [`container_data_start`]),
/// yielding an absolute [`CborSpan`].
fn compose_span(data_start: usize, relative: Range<usize>) -> CborSpan {
    CborSpan {
        start: data_start + relative.start,
        end: data_start + relative.end,
    }
}

/// Encode a definite-length CBOR array header (major type 4) for `len`
/// items, used by [`MatchCtx::check_cborseq_control`] to reassemble a
/// `.cborseq`-constrained byte string's contents into a decodable array.
fn encode_array_header(len: u64) -> Vec<u8> {
    if len <= 23 {
        vec![0x80 | len as u8]
    } else if len <= 0xFF {
        vec![0x98, len as u8]
    } else if len <= 0xFFFF {
        let b = (len as u16).to_be_bytes();
        vec![0x99, b[0], b[1]]
    } else if len <= 0xFFFF_FFFF {
        let b = (len as u32).to_be_bytes();
        vec![0x9a, b[0], b[1], b[2], b[3]]
    } else {
        let b = len.to_be_bytes();
        vec![0x9b, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]
    }
}

/// The rule a check against `cddl` will actually start from, or `None` if there is none.
///
/// `None` means two different things, both of which make the check fail: `root` named a rule the
/// schema does not define, or no root was requested and the schema defines no rules at all.
///
/// Public so that a caller reporting a verdict can report the rule the verdict is *about*. With no
/// `--rule` the start rule is the first in document order, which is a choice a caller cannot
/// otherwise see -- and if it reimplemented the fallback it would be a second copy of this rule,
/// free to disagree with the one the matcher used.
pub fn resolve_root<'c>(cddl: &'c Cddl, root: Option<&'c str>) -> Option<&'c str> {
    match root {
        Some(name) => {
            if cddl.rules.iter().any(|r| r.name == name) {
                Some(name)
            } else {
                None
            }
        }
        None => cddl.rules.first().map(|r| r.name.as_str()),
    }
}

fn occur_bounds(occur: Option<&Occur>) -> (u64, Option<u64>) {
    match occur {
        None => (1, Some(1)), // Default: exactly once
        Some(Occur::Optional) => (0, Some(1)),
        Some(Occur::OneOrMore) => (1, None),
        Some(Occur::Bounded { lower, upper }) => (lower.unwrap_or(0), *upper),
    }
}

/// The name in a type that is nothing but one non-generic, unconstrained
/// typename, which is the shape a group inclusion arrives in.
fn bare_typename(ty: &Type) -> Option<&str> {
    let [t1] = ty.choices.as_slice() else {
        return None;
    };
    if t1.constraint.is_some() {
        return None;
    }
    match &t1.base {
        Type2::Typename {
            name, args: None, ..
        } => Some(name),
        _ => None,
    }
}

fn item_description(item: &Item<'_>) -> String {
    match item {
        Item::Unsigned(n) => format!("uint({n})"),
        Item::Negative(n) => format!("nint({n})"),
        Item::Bytes(b) => format!("bytes({} bytes)", b.len()),
        Item::Text(s) => {
            if s.len() > 32 {
                format!("tstr(\"{:.32}…\")", s)
            } else {
                format!("tstr({s:?})")
            }
        }
        Item::Array(a) => format!("array({} items)", a.len()),
        Item::Map(m) => format!("map({} keys)", m.len()),
        Item::Tag(t) => format!("tag({})", t.tag),
        Item::Bool(b) => format!("{b}"),
        Item::Null => "null".to_string(),
        Item::Undefined => "undefined".to_string(),
        Item::Simple(n) => format!("simple({n})"),
        Item::Float(f) => format!("float({})", float_to_f64(f)),
    }
}

fn value_description(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => format!("{s:?}"),
        Value::Bytes(b) => {
            let hex: String = b.bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("h'{hex}'")
        }
    }
}

fn type1_description(t1: &Type1) -> String {
    type2_description(&t1.base)
}

fn type2_description(t2: &Type2) -> String {
    match t2 {
        Type2::Any(_) => "#".to_string(),
        Type2::Value(v) => value_description(v),
        Type2::Typename { name, .. } => name.clone(),
        Type2::Map(_) => "map".to_string(),
        Type2::Array(_) => "array".to_string(),
        Type2::Tagged { tag, .. } => match tag {
            Some(HeadNumber::Literal(n)) => format!("#6.{n}(…)"),
            _ => "#6(…)".to_string(),
        },
        Type2::MajorType { major, ai, .. } => match ai {
            Some(HeadNumber::Literal(n)) => format!("#{major}.{n}"),
            _ => format!("#{major}"),
        },
        Type2::ParenType(_) => "(…)".to_string(),
        Type2::EnumGroup(_) | Type2::EnumRef { .. } => "&(…)".to_string(),
        Type2::Unwrap { name, .. } => format!("~{name}"),
    }
}

fn member_key_description(mk: Option<&MemberKey>) -> String {
    match mk {
        None => String::new(),
        Some(MemberKey::Bareword { name, .. }) => name.clone(),
        Some(MemberKey::Value { key, .. }) => value_description(key),
        Some(MemberKey::Type { key, .. }) => type1_description(key),
    }
}

fn float_to_f64(f: &Float) -> f64 {
    match f {
        Float::F16(bits) => f16_to_f64(*bits),
        Float::F32(bits) => f32::from_bits(*bits) as f64,
        Float::F64(bits) => f64::from_bits(*bits),
    }
}

/// IEEE 754 half-precision (f16) to f64 conversion.
///
/// Shared with [`crate::ir::interp`] rather than reimplemented there: the two
/// matchers are differentially tested against each other, so a second
/// conversion that rounded differently would show up as a verdict
/// disagreement attributable to neither matcher's semantics.
pub(crate) fn f16_to_f64(bits: u16) -> f64 {
    let sign: u64 = ((bits >> 15) as u64) << 63;
    let exp = (bits >> 10) & 0x1F;
    let mant = (bits & 0x3FF) as u64;

    let result_bits: u64 = if exp == 0 {
        if mant == 0 {
            sign // ±0
        } else {
            // Subnormal: shift up to normal
            let leading = mant.leading_zeros() - (64 - 10);
            let e = (1023 - 14 - leading) as u64;
            let m = (mant << (leading + 1)) & 0x3FF;
            sign | (e << 52) | (m << 42)
        }
    } else if exp == 0x1F {
        if mant == 0 {
            sign | 0x7FF0_0000_0000_0000 // ±Inf
        } else {
            sign | 0x7FF8_0000_0000_0000 // NaN
        }
    } else {
        sign | ((exp as u64 + 1023 - 15) << 52) | (mant << 42)
    };
    f64::from_bits(result_bits)
}

/// A number held in the class RFC 8610 §2.2.2.1 gives it.
///
/// That section allows ranges "between integers (matching integer values) or
/// between floating-point values (matching floating-point values)" and calls
/// a mixed-class range "NOT DEFINED", so a range's class is part of its type.
/// Reducing both the bounds and the data item to `f64`, which the range
/// checks used to do, erases exactly the distinction being drawn.
///
/// Integers are kept as `i128` rather than `f64` for a second reason: a bound
/// at the top of the 64-bit range is otherwise decided by rounding, since
/// `9223372036854775806` and `9223372036854775807` are the same `f64`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    /// Which of §2.2.2.1's two numeric classes this is.
    fn is_int(self) -> bool {
        matches!(self, Num::Int(_))
    }

    /// The value as an `f64`, for the `.size (lo..hi)` length comparisons,
    /// where the class carries no meaning.
    fn as_f64(self) -> f64 {
        match self {
            Num::Int(n) => n as f64,
            Num::Float(f) => f,
        }
    }

    /// Ordering within one class. `None` when the classes differ — §2.2.2.1
    /// orders nothing across them — or when a float is NaN. Callers must read
    /// `None` as "does not match" rather than as "equal".
    fn cmp_in_class(self, other: Num) -> Option<Ordering> {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => Some(a.cmp(&b)),
            (Num::Float(a), Num::Float(b)) => a.partial_cmp(&b),
            _ => None,
        }
    }
}

impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Num::Int(n) => write!(f, "{n}"),
            // The class is the whole point of this type, so an integral float
            // still prints a fractional part: "expected 0..2, got 1" would
            // otherwise read as an arithmetic failure rather than a class one.
            Num::Float(v) if v.fract() == 0.0 && v.is_finite() => write!(f, "{v:.1}"),
            Num::Float(v) => write!(f, "{v}"),
        }
    }
}

fn item_as_num(item: &Item<'_>) -> Option<Num> {
    match item {
        Item::Unsigned(n) => Some(Num::Int(i128::from(*n))),
        // `Item::Negative` already holds the value, not the encoded argument.
        Item::Negative(n) => Some(Num::Int(i128::from(*n))),
        Item::Float(f) => Some(Num::Float(float_to_f64(f))),
        _ => None,
    }
}

fn value_as_num(v: &Value) -> Option<Num> {
    match v {
        Value::Int(n) => Some(Num::Int(i128::from(*n))),
        Value::Float(f) => Some(Num::Float(*f)),
        _ => None,
    }
}

fn item_as_f64(item: &Item<'_>) -> Option<f64> {
    match item {
        Item::Unsigned(n) => Some(*n as f64),
        Item::Negative(n) => Some(*n as f64),
        Item::Float(f) => Some(float_to_f64(f)),
        _ => None,
    }
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(n) => Some(*n as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

/// The byte count `.size` controls, for the two types RFC 8610 §3.8.1 defines
/// it as a length on. An array's or a map's element count is deliberately not
/// one of them -- see [`MatchCtx::check_size`].
fn string_len(item: &Item<'_>) -> Option<u64> {
    match item {
        Item::Text(s) => Some(s.len() as u64),
        Item::Bytes(b) => Some(b.len() as u64),
        _ => None,
    }
}

fn item_major_type(item: &Item<'_>) -> u8 {
    match item {
        Item::Unsigned(_) => 0,
        Item::Negative(_) => 1,
        Item::Bytes(_) => 2,
        Item::Text(_) => 3,
        Item::Array(_) => 4,
        Item::Map(_) => 5,
        Item::Tag(_) => 6,
        Item::Bool(_) | Item::Null | Item::Undefined | Item::Simple(_) | Item::Float(_) => 7,
    }
}

fn item_ai_value(item: &Item<'_>) -> Option<u64> {
    match item {
        Item::Bool(false) => Some(20),
        Item::Bool(true) => Some(21),
        Item::Null => Some(22),
        Item::Undefined => Some(23),
        Item::Simple(n) => Some(*n as u64),
        Item::Float(Float::F16(_)) => Some(25),
        Item::Float(Float::F32(_)) => Some(26),
        Item::Float(Float::F64(_)) => Some(27),
        _ => None,
    }
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::build_cddl};

    fn schema(src: &str) -> Cddl {
        let pairs = lex(src).unwrap_or_else(|e| panic!("parse: {e}"));
        build_cddl(pairs).unwrap_or_else(|e| panic!("build: {e}"))
    }

    fn check(cbor: &[u8], cddl_src: &str) -> Vec<CborMismatch> {
        check_cbor(cbor, &schema(cddl_src), None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"))
    }

    fn ok(cbor: &[u8], cddl_src: &str) {
        let m = check(cbor, cddl_src);
        assert!(m.is_empty(), "expected ok, got mismatches: {m:#?}");
    }

    fn fail(cbor: &[u8], cddl_src: &str) {
        let m = check(cbor, cddl_src);
        assert!(!m.is_empty(), "expected mismatch but got none");
    }

    // Encode a single uint.
    fn uint(n: u64) -> Vec<u8> {
        if n <= 23 {
            vec![n as u8]
        } else if n <= 0xFF {
            vec![0x18, n as u8]
        } else if n <= 0xFFFF {
            let b = n.to_be_bytes();
            vec![0x19, b[6], b[7]]
        } else {
            let b = n.to_be_bytes();
            vec![0x1a, b[4], b[5], b[6], b[7]]
        }
    }

    // Encode a negative integer (value stored as -1-n CBOR-style; n >= 0)
    fn nint(n: u64) -> Vec<u8> {
        let mut v = uint(n);
        v[0] |= 0x20;
        v
    }

    fn text(s: &str) -> Vec<u8> {
        let mut v = encode_uint_head(0x60, s.len() as u64);
        v.extend_from_slice(s.as_bytes());
        v
    }

    fn bytes_val(b: &[u8]) -> Vec<u8> {
        let mut v = encode_uint_head(0x40, b.len() as u64);
        v.extend_from_slice(b);
        v
    }

    fn bool_val(b: bool) -> Vec<u8> {
        vec![if b { 0xf5 } else { 0xf4 }]
    }

    fn null_val() -> Vec<u8> {
        vec![0xf6]
    }

    fn array(items: &[Vec<u8>]) -> Vec<u8> {
        let mut v = encode_uint_head(0x80, items.len() as u64);
        for i in items {
            v.extend_from_slice(i);
        }
        v
    }

    fn map_val(pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut v = encode_uint_head(0xa0, pairs.len() as u64);
        for (k, val) in pairs {
            v.extend_from_slice(k);
            v.extend_from_slice(val);
        }
        v
    }

    fn tagged(tag: u64, inner: Vec<u8>) -> Vec<u8> {
        let mut v = encode_uint_head(0xc0, tag);
        v.extend_from_slice(&inner);
        v
    }

    fn encode_uint_head(base: u8, n: u64) -> Vec<u8> {
        if n <= 23 {
            vec![base | n as u8]
        } else if n <= 0xFF {
            vec![base | 24, n as u8]
        } else if n <= 0xFFFF {
            let b = (n as u16).to_be_bytes();
            vec![base | 25, b[0], b[1]]
        } else if n <= 0xFFFF_FFFF {
            let b = (n as u32).to_be_bytes();
            vec![base | 26, b[0], b[1], b[2], b[3]]
        } else {
            let b = n.to_be_bytes();
            vec![base | 27, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]
        }
    }

    // ── Primitives ────────────────────────────────────────────────────────

    #[test]
    fn uint_matches_uint() {
        ok(&uint(42), "x = uint");
    }

    #[test]
    fn uint_rejects_tstr() {
        fail(&text("hi"), "x = uint");
    }

    #[test]
    fn nint_matches_nint() {
        ok(&nint(4), "x = nint");
    }

    #[test]
    fn int_matches_uint() {
        ok(&uint(0), "x = int");
    }

    #[test]
    fn int_matches_nint() {
        ok(&nint(1), "x = int");
    }

    #[test]
    fn tstr_matches_text() {
        ok(&text("hello"), "x = tstr");
    }

    #[test]
    fn tstr_rejects_uint() {
        fail(&uint(1), "x = tstr");
    }

    #[test]
    fn bstr_matches_bytes() {
        ok(&bytes_val(b"\xde\xad"), "x = bstr");
    }

    #[test]
    fn bool_matches() {
        ok(&bool_val(true), "x = bool");
    }

    #[test]
    fn null_matches() {
        ok(&null_val(), "x = null");
    }

    #[test]
    fn any_matches_anything() {
        ok(&uint(99), "x = #");
    }

    // ── Literal values ────────────────────────────────────────────────────

    #[test]
    fn literal_uint_matches() {
        ok(&uint(7), "x = 7");
    }

    #[test]
    fn literal_uint_mismatch() {
        fail(&uint(8), "x = 7");
    }

    #[test]
    fn literal_text_matches() {
        ok(&text("hi"), r#"x = "hi""#);
    }

    #[test]
    fn literal_text_mismatch() {
        fail(&text("bye"), r#"x = "hi""#);
    }

    // ── Union ─────────────────────────────────────────────────────────────

    #[test]
    fn union_first_branch() {
        ok(&uint(1), "x = uint / tstr");
    }

    #[test]
    fn union_second_branch() {
        ok(&text("a"), "x = uint / tstr");
    }

    #[test]
    fn union_no_match() {
        fail(&bool_val(true), "x = uint / tstr");
    }

    // ── Arrays ────────────────────────────────────────────────────────────

    #[test]
    fn array_fixed() {
        ok(&array(&[uint(1), text("two")]), "x = [uint, tstr]");
    }

    #[test]
    fn array_wrong_elem_type() {
        fail(&array(&[text("one"), text("two")]), "x = [uint, tstr]");
    }

    #[test]
    fn array_wrong_length() {
        fail(&array(&[uint(1)]), "x = [uint, tstr]");
    }

    #[test]
    fn array_optional_elem_absent() {
        ok(&array(&[uint(1)]), "x = [uint, ? tstr]");
    }

    #[test]
    fn array_optional_elem_present() {
        ok(&array(&[uint(1), text("y")]), "x = [uint, ? tstr]");
    }

    #[test]
    fn array_star_zero() {
        ok(&array(&[]), "x = [* uint]");
    }

    #[test]
    fn array_star_many() {
        ok(&array(&[uint(1), uint(2), uint(3)]), "x = [* uint]");
    }

    #[test]
    fn array_plus_zero() {
        fail(&array(&[]), "x = [+ uint]");
    }

    // ── Named group spliced into an array (bug fix) ─────────────────────────
    //
    // A bare `Foo,` entry with no member key inside an array group is a
    // group inclusion when `Foo` resolves to a named group rule (per RFC
    // 8610 §3.5's positional-array-splice reading), exactly like the
    // already-supported map-inclusion case. Regression: `try_match_array_choice`
    // used to hand the *whole* referenced group to a single array item
    // (via `match_rule_name`) instead of splicing its own entries in
    // positionally, so `Headers` (a 2-field group) never matched against
    // two separate array slots.

    #[test]
    fn named_group_spliced_into_array_matches() {
        ok(
            &array(&[bytes_val(b"\x01"), bytes_val(b"\x02")]),
            "x = [ Headers ]\nHeaders = ( protected: bstr, unprotected: bstr )",
        );
    }

    #[test]
    fn named_group_spliced_into_array_with_trailing_fields() {
        ok(
            &array(&[bytes_val(b"\x01"), bytes_val(b"\x02"), uint(3)]),
            "x = [ Headers, c: uint ]\nHeaders = ( a: bstr, b: bstr )",
        );
    }

    #[test]
    fn named_group_spliced_into_array_wrong_arity_fails() {
        // Only one of `Headers`'s two fields present — must fail, not
        // silently match `Headers` against a single item.
        fail(
            &array(&[bytes_val(b"\x01")]),
            "x = [ Headers ]\nHeaders = ( protected: bstr, unprotected: bstr )",
        );
    }

    #[test]
    fn bare_typename_in_array_still_matches_per_item() {
        // A bare reference to an ordinary *type* rule (not a group rule)
        // must still be matched per-item, exactly as before this fix.
        ok(&array(&[uint(1), uint(2)]), "x = [y, y]\ny = uint");
    }

    // ── Maps ──────────────────────────────────────────────────────────────

    #[test]
    fn map_simple() {
        let cbor = map_val(&[(text("name"), text("Alice")), (text("age"), uint(30))]);
        ok(&cbor, "x = { name: tstr, age: uint }");
    }

    #[test]
    fn map_wrong_value_type() {
        let cbor = map_val(&[(text("name"), uint(42)), (text("age"), uint(30))]);
        fail(&cbor, "x = { name: tstr, age: uint }");
    }

    #[test]
    fn map_missing_required_key() {
        let cbor = map_val(&[(text("name"), text("Bob"))]);
        fail(&cbor, "x = { name: tstr, age: uint }");
    }

    #[test]
    fn map_optional_key_absent() {
        let cbor = map_val(&[(text("name"), text("Bob"))]);
        ok(&cbor, "x = { name: tstr, ? age: uint }");
    }

    // ── Tagged items ──────────────────────────────────────────────────────

    #[test]
    fn tagged_matches() {
        ok(&tagged(1, uint(42)), "x = #6.1(uint)");
    }

    #[test]
    fn tagged_wrong_tag() {
        fail(&tagged(2, uint(42)), "x = #6.1(uint)");
    }

    #[test]
    fn tagged_wrong_inner() {
        fail(&tagged(1, text("nope")), "x = #6.1(uint)");
    }

    // ── Range constraints ─────────────────────────────────────────────────

    #[test]
    fn range_inclusive_ok() {
        ok(&uint(5), "x = 0..10");
    }

    #[test]
    fn range_inclusive_boundary() {
        ok(&uint(10), "x = 0..10");
    }

    #[test]
    fn range_exclusive_boundary_fail() {
        fail(&uint(10), "x = 0...10");
    }

    // RFC 8610 §2.2.2.1's own worked example: `byte1 = 0...first-non-byte`
    // with `first-non-byte = 256` is stated to be equivalent to
    // `byte = 0..255` — the named upper bound must resolve and enforce
    // exactly as if `256` had been written literally.
    #[test]
    fn range_named_upper_bound_boundary_ok() {
        ok(&uint(255), "x = 0...first-non-byte\nfirst-non-byte = 256");
    }

    #[test]
    fn range_named_upper_bound_excludes_value() {
        fail(&uint(256), "x = 0...first-non-byte\nfirst-non-byte = 256");
    }

    #[test]
    fn range_named_lower_bound_is_enforced() {
        fail(&uint(1), "x = lowest..10\nlowest = 2");
    }

    #[test]
    fn range_named_bound_chain_of_aliases_resolves() {
        ok(&uint(255), "x = 0...top\ntop = mid\nmid = 256");
        fail(&uint(256), "x = 0...top\ntop = mid\nmid = 256");
    }

    // ── Range numeric class (RFC 8610 §2.2.2.1) ───────────────────────────
    //
    // "CDDL currently only allows ranges between integers (matching integer
    // values) or between floating-point values (matching floating-point
    // values)", with `BAD-range1 = 0..10.0` given as "NOT DEFINED". The
    // bounds' class is part of the type, so a range matches data items of
    // that class and no other.

    #[test]
    fn an_integer_range_does_not_match_a_float() {
        // 1.0 as f16, f32 and f64. Each is inside 0..10 numerically and
        // outside it by class.
        fail(&[0xf9, 0x3c, 0x00], "x = 0..10");
        fail(&[0xfa, 0x3f, 0x80, 0x00, 0x00], "x = 0..10");
        fail(&[0xfb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0], "x = 0..10");
        fail(&[0xf9, 0x3c, 0x00], "x = 0...10");
        fail(&[0xf9, 0x3c, 0x00], "x = -10..10");
    }

    #[test]
    fn a_float_range_does_not_match_an_integer() {
        fail(&uint(0), "x = 0.0..2.0");
        fail(&uint(1), "x = 0.0..2.0");
        // The negative half of the class, for the same reason.
        fail(&[0x20], "x = -2.0..2.0"); // -1
    }

    #[test]
    fn a_float_range_matches_a_float() {
        ok(&[0xf9, 0x3c, 0x00], "x = 0.0..2.0"); // 1.0_f16
        ok(&[0xfb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0], "x = 0.0..2.0"); // 1.0_f64
        fail(&[0xfb, 0x40, 0x08, 0, 0, 0, 0, 0, 0], "x = 0.0..2.0"); // 3.0_f64
    }

    #[test]
    fn the_class_comes_from_the_resolved_bound_not_the_use_site() {
        // §2.2.2.1's own `byte = 0..max-byte` shape: nothing at the use site
        // says the range is an integer one, and it is.
        ok(&uint(255), "x = 0..max-byte\nmax-byte = 255");
        fail(&[0xf9, 0x3c, 0x00], "x = 0..max-byte\nmax-byte = 255");
        // And through a float alias, the other way.
        ok(&[0xf9, 0x3c, 0x00], "x = 0.0..top\ntop = 2.0");
        fail(&uint(1), "x = 0.0..top\ntop = 2.0");
    }

    #[test]
    fn mixed_class_bounds_match_nothing() {
        // §2.2.2.1's `BAD-range1`/`BAD-range2`. Neither class of item can
        // match a type the RFC does not define.
        fail(&uint(1), "x = 0..10.0");
        fail(&[0xf9, 0x3c, 0x00], "x = 0..10.0");
        fail(&uint(1), "x = 0.0..10");
        fail(&[0xf9, 0x3c, 0x00], "x = 0.0..10");
    }

    #[test]
    fn a_nan_is_in_no_float_range() {
        fail(&[0xf9, 0x7e, 0x00], "x = 0.0..2.0");
    }

    #[test]
    fn a_wide_integer_range_is_decided_by_value_not_by_rounding() {
        // 9223372036854775806 and ...807 are the same `f64`, so comparing as
        // `f64` would put the first outside an exclusive range ending at the
        // second.
        let near_max = [0x1b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe];
        ok(&near_max, "x = 0...9223372036854775807");
        let at_max = [0x1b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        fail(&at_max, "x = 0...9223372036854775807");
        ok(&at_max, "x = 0..9223372036854775807");
    }

    #[test]
    fn a_non_numeric_item_still_fails_a_range() {
        fail(&text("hi"), "x = 0..10");
        fail(&text("hi"), "x = 0.0..2.0");
    }

    // ── Group enumeration (RFC 8610 §2.2.2.2) ─────────────────────────────

    /// §2.2.2.2's own example, written as the RFC writes it.
    ///
    /// `&basecolors` is "any value that is within the set of values that the
    /// values of the group given can take", so the keys are documentary and
    /// the type is the choice `0 / 1 / ... / 7`.
    #[test]
    fn a_named_group_enumerates_its_values() {
        const COLORS: &str = "\
terminal-color = &basecolors
basecolors = (
  black: 0, red: 1, green: 2, yellow: 3,
  blue: 4, magenta: 5, cyan: 6, white: 7,
)";
        ok(&uint(0), COLORS);
        ok(&uint(7), COLORS);
        fail(&uint(8), COLORS);
        fail(&text("red"), COLORS);
        // The defect this pins: the named form used to impose no constraint
        // at all, so every one of these matched.
        fail(&[0xf6], COLORS); // null
        fail(&map_val(&[(text("black"), uint(0))]), COLORS);
    }

    /// The other half of the same example: a nested group contributes its
    /// values, so `extended-color` is `basecolors`' eight plus four more.
    #[test]
    fn a_nested_group_contributes_its_values() {
        const EXTENDED: &str = "\
extended-color = &(
  basecolors,
  orange: 8, pink: 9, purple: 10, brown: 11,
)
basecolors = ( black: 0, red: 1 )";
        ok(&uint(1), EXTENDED);
        ok(&uint(11), EXTENDED);
        fail(&uint(12), EXTENDED);
    }

    /// Every rule of the name contributes (§3.9's `//=`), and every group
    /// choice of each (not just the first, which was D10).
    #[test]
    fn every_rule_and_every_choice_of_the_name_contributes() {
        ok(&uint(2), "x = &g\ng = (a: 1)\ng //= (b: 2)");
        ok(&uint(2), "x = &g\ng = (a: 1 // b: 2)");
        fail(&uint(3), "x = &g\ng = (a: 1 // b: 2)");
    }

    /// `&` applies to a group. A name that denotes no group enumerates no
    /// values, and no value is within an empty set -- the reading `ir::splice`
    /// takes for `& $$unplugged-socket`.
    #[test]
    fn a_name_that_is_not_a_group_enumerates_nothing() {
        fail(&uint(1), "x = &g\ng = 1");
        fail(&uint(1), "x = &$$nowhere");
    }

    /// A group that reaches itself terminates. `&b` with `b = (x: &b)` has no
    /// CBOR nesting to bound it, so the bound has to come from the schema
    /// walk; the answer is a mismatch, reached rather than diverged to.
    #[test]
    fn a_self_referential_enumeration_terminates() {
        fail(&uint(1), "a = &b\nb = (x: &b)");
        fail(&uint(1), "a = &b\nb = (c)\nc = (b)");
        // A cycle that passes through a member still admits the members it
        // reaches on the way.
        ok(&uint(1), "a = &b\nb = (x: 1, y: &b)");
    }

    // ── Control size ──────────────────────────────────────────────────────

    #[test]
    fn size_ok() {
        ok(&text("hi"), "x = tstr .size 2");
    }

    #[test]
    fn size_fail() {
        fail(&text("hello"), "x = tstr .size 2");
    }

    #[test]
    fn size_range_ok() {
        ok(&text("hello"), "x = tstr .size (1..10)");
    }

    #[test]
    fn size_range_too_short() {
        fail(&text(""), "x = tstr .size (1..10)");
    }

    #[test]
    fn size_range_too_long() {
        fail(&text("hello world!!"), "x = tstr .size (1..10)");
    }

    /// §3.8.1's own example: "`audio_sample = uint .size 3 ; 24-bit,
    /// equivalent to 0...16777216`". A *value* range, not a byte count — the
    /// section says in as many words that this "is not a representation
    /// constraint", so the encoding the sender chose does not enter into it.
    #[test]
    fn size_on_a_uint_is_a_value_range() {
        const SAMPLE: &str = "audio_sample = uint .size 3";
        ok(&uint(16777215), SAMPLE);
        fail(&uint(16777216), SAMPLE);

        ok(&uint(255), "x = uint .size 1");
        fail(&uint(256), "x = uint .size 1");
        ok(&uint(65535), "x = uint .size 2");
        fail(&uint(65536), "x = uint .size 2");
    }

    /// A byte count that cannot bound a CBOR integer is satisfied, not an
    /// overflow: `256**8` already admits every `uint`.
    #[test]
    fn a_size_wider_than_the_integer_is_vacuous() {
        let u64_max = [0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        ok(&u64_max, "x = uint .size 8");
        ok(&u64_max, "x = uint .size 20");
    }

    /// §3.8.1 states the equivalence for unsigned integers, and `0...BYTES_N`
    /// holds no negative value in any case.
    #[test]
    fn a_negative_integer_is_not_in_any_size_range() {
        fail(&[0x20], "x = int .size 1"); // -1
    }

    /// The range form on an integer target: each byte count in the range
    /// denotes a value range of its own and the item need only fit one, so the
    /// widest bound decides.
    #[test]
    fn a_size_range_on_a_uint_takes_the_widest_bound() {
        ok(&uint(65535), "x = uint .size (1..2)");
        fail(&uint(65536), "x = uint .size (1..2)");
        // Exclusive, so the byte counts are 1 and 2 and the bound is 256**2.
        fail(&uint(65536), "x = uint .size (1...3)");
    }

    /// §3.8.1 defines `.size` for text strings, byte strings and unsigned
    /// integers. An array's element count is not one of them, so a schema that
    /// asks is left alone rather than answered — `ir::interp` leaves it alone
    /// too.
    #[test]
    fn size_does_not_count_array_elements() {
        ok(&[0x82, 0x01, 0x02], "x = [* int] .size 1"); // [1, 2]
    }

    // ── .ne control operator ──────────────────────────────────────────────

    #[test]
    fn ne_ok() {
        ok(&uint(5), "x = uint .ne 0");
    }

    #[test]
    fn ne_fail_equal() {
        fail(&uint(0), "x = uint .ne 0");
    }

    // ── /= type extension ─────────────────────────────────────────────────

    #[test]
    fn type_extend_matches_first() {
        ok(&uint(1), "x = uint\nx /= tstr");
    }

    #[test]
    fn type_extend_matches_second() {
        ok(&text("a"), "x = uint\nx /= tstr");
    }

    #[test]
    fn type_extend_no_match() {
        fail(&bool_val(true), "x = uint\nx /= tstr");
    }

    // ── check_cbor / check_cbor_traced equivalence ──────────────────────────

    fn assert_traced_matches_untraced(cbor: &[u8], cddl_src: &str) {
        let cddl = schema(cddl_src);
        let untraced = check_cbor(cbor, &cddl, None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        let (traced, trace) = check_cbor_traced(cbor, &cddl, None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert_eq!(untraced, traced, "trace wrapper changed mismatch results");
        assert!(!trace.is_empty(), "expected at least one trace event");
        let root_span = CborSpan {
            start: 0,
            end: cbor.len(),
        };
        assert_eq!(
            trace[0].cbor_span,
            Some(root_span),
            "root trace event should span the whole CBOR input"
        );
    }

    #[test]
    fn traced_matches_untraced_on_success() {
        assert_traced_matches_untraced(&uint(42), "x = uint");
    }

    #[test]
    fn traced_matches_untraced_on_failure() {
        assert_traced_matches_untraced(&bool_val(true), "x = uint");
    }

    #[test]
    fn traced_matches_untraced_on_nested_map() {
        assert_traced_matches_untraced(
            &{
                let mut v = vec![0xa1];
                v.extend(text("a"));
                v.extend(uint(1));
                v
            },
            "x = { a: uint }",
        );
    }

    #[test]
    fn nested_array_element_cbor_span_is_absolute() {
        // x = [uint, y], y = tstr
        // CBOR: [1, "hi"] => 0x82 0x01 0x62 'h' 'i' (5 bytes total).
        // Element 0 (uint 1) occupies byte 1..2; element 1 ("hi") occupies
        // bytes 2..5 (0x62 header + 2 chars). The inner rule `y` is matched
        // against element 1, so its trace event's cbor_span must reflect
        // element 1's *absolute* position in the outer buffer (2..5), not a
        // position relative to the array's own data sub-slice (1..4).
        let cbor = array(&[uint(1), text("hi")]);
        let cddl = schema("x = [uint, y]\ny = tstr");
        let (mismatches, trace) = check_cbor_traced(&cbor, &cddl, None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert!(
            mismatches.is_empty(),
            "expected match, got: {mismatches:#?}"
        );

        let y_event = trace
            .iter()
            .find(|e| e.rule_name == "y")
            .expect("expected a trace event for rule `y`");
        assert_eq!(y_event.cbor_span, Some(CborSpan { start: 2, end: 5 }));
    }

    #[test]
    fn nested_map_value_cbor_span_is_absolute() {
        // x = { a: y }, y = tstr
        // CBOR: {"a": "v"} => 0xa1 0x61 'a' 0x61 'v' (5 bytes total).
        // The value "v" occupies bytes 3..5; the inner rule `y` is matched
        // against it, so its trace event's cbor_span must be 3..5.
        let cbor = map_val(&[(text("a"), text("v"))]);
        let cddl = schema("x = { a: y }\ny = tstr");
        let (mismatches, trace) = check_cbor_traced(&cbor, &cddl, None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert!(
            mismatches.is_empty(),
            "expected match, got: {mismatches:#?}"
        );

        let y_event = trace
            .iter()
            .find(|e| e.rule_name == "y")
            .expect("expected a trace event for rule `y`");
        assert_eq!(y_event.cbor_span, Some(CborSpan { start: 3, end: 5 }));
    }

    #[test]
    fn tagged_inner_cbor_span_is_absolute() {
        // x = #6.1(y), y = uint
        // CBOR: #6.1(42) => 0xc1 0x18 0x2a (3 bytes total).
        // The inner value 42 occupies bytes 1..3; the inner rule `y` is
        // matched against it, so its trace event's cbor_span must be 1..3.
        let cbor = tagged(1, uint(42));
        let cddl = schema("x = #6.1(y)\ny = uint");
        let (mismatches, trace) = check_cbor_traced(&cbor, &cddl, None, &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert!(
            mismatches.is_empty(),
            "expected match, got: {mismatches:#?}"
        );

        let y_event = trace
            .iter()
            .find(|e| e.rule_name == "y")
            .expect("expected a trace event for rule `y`");
        assert_eq!(y_event.cbor_span, Some(CborSpan { start: 1, end: 3 }));
    }

    // ── RFC 8610 §3.9 socket/plug: `//=` group extension ────────────────────

    const TWO_EXTENSIONS: &str = "\
        x = { * $$c }\n\
        $$c //= ( &(a: 1) => uint )\n\
        $$c //= ( &(b: 2) => uint )\n";

    #[test]
    fn group_extension_first_choice_matches() {
        ok(&map_val(&[(uint(1), uint(99))]), TWO_EXTENSIONS);
    }

    #[test]
    fn group_extension_second_choice_matches() {
        // Regression: the group-name lookup previously used find_map and only
        // ever returned the *first* rule sharing a `//=`-extended name, so
        // the second extension's key (2) was invisible to the matcher and
        // any value at that key passed silently.
        ok(&map_val(&[(uint(2), uint(99))]), TWO_EXTENSIONS);
    }

    #[test]
    fn group_extension_second_choice_wrong_value_type_fails() {
        fail(&map_val(&[(uint(2), text("garbage"))]), TWO_EXTENSIONS);
    }

    #[test]
    fn group_extension_both_choices_match() {
        // `*` is zero or more *repetitions* of the group choice, and each
        // repetition picks its plug independently, so one of each plug is two
        // repetitions and matches. Neither reading the splice as a plain
        // concatenation nor reading it as a single choice gets this right:
        // the first demands both plugs every time, the second permits only
        // one plug however many repetitions are taken.
        ok(
            &map_val(&[(uint(1), uint(1)), (uint(2), uint(2))]),
            TWO_EXTENSIONS,
        );
    }

    // ── RFC 8610 §3.9: the plugs are a group *choice* ───────────────────────

    /// Two plugs on a socket spliced exactly once: §3.9's group choice, with
    /// one repetition, so exactly one plug.
    const MANDATORY_SOCKET: &str = "\
        x = { 0 => int, $$ext }\n\
        $$ext //= ( 1 => int )\n\
        $$ext //= ( 3 => tstr )\n";

    #[test]
    fn a_mandatory_socket_takes_either_plug_alone() {
        // Regression (D11): the plugs' entries were concatenated into one
        // group, so a single plug left the other's key missing and `{0:0, 1:1}`
        // was rejected.
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1))]),
            MANDATORY_SOCKET,
        );
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(3), text("a"))]),
            MANDATORY_SOCKET,
        );
    }

    #[test]
    fn a_mandatory_socket_does_not_take_both_plugs_at_once() {
        // The other direction of the same defect: a concatenation accepted
        // both plugs together, which is the one thing a group choice spliced
        // once does not permit.
        fail(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(3), text("a"))]),
            MANDATORY_SOCKET,
        );
    }

    #[test]
    fn a_mandatory_socket_still_requires_a_plug() {
        fail(&map_val(&[(uint(0), uint(0))]), MANDATORY_SOCKET);
    }

    #[test]
    fn a_plug_spliced_once_is_all_or_nothing() {
        // An exactly-once splice promotes nothing to optional, so a plug of
        // two entries is matched whole: half of one is not a repetition.
        const MULTI: &str = "\
            x = { 0 => int, $$ext }\n\
            $$ext //= ( 1 => int, 2 => int )\n\
            $$ext //= ( 3 => tstr, 4 => tstr )\n";
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(2), uint(2))]),
            MULTI,
        );
        fail(&map_val(&[(uint(0), uint(0)), (uint(1), uint(1))]), MULTI);
    }

    #[test]
    fn an_optional_socket_takes_at_most_one_plug() {
        // `?` is at most one repetition, so either plug or neither — but not
        // both, which a concatenation used to allow.
        const OPT: &str = "\
            x = { ? $$ext }\n\
            $$ext //= ( 1 => int )\n\
            $$ext //= ( 3 => tstr )\n";
        ok(&map_val(&[]), OPT);
        ok(&map_val(&[(uint(3), text("a"))]), OPT);
        fail(&map_val(&[(uint(1), uint(1)), (uint(3), text("a"))]), OPT);
    }

    #[test]
    fn the_plugs_of_an_array_socket_are_a_choice_too() {
        // The array matcher walks the resolved group with its own code path,
        // so it needs its own case.
        // Both plugs have two entries because a single-entry plug written
        // `( int )` parses as a parenthesised *type*, not as a group, and the
        // inclusion path never sees it.
        const ARR: &str = "\
            x = [ int, $$ext ]\n\
            $$ext //= ( int, int )\n\
            $$ext //= ( tstr, tstr )\n";
        ok(&array(&[uint(0), uint(1), uint(2)]), ARR);
        ok(&array(&[uint(0), text("a"), text("b")]), ARR);
        fail(&array(&[uint(0), uint(1), text("a")]), ARR);
    }

    // ── RFC 8610 §3.2/§3.9: occurrence on a group-inclusion entry ───────────

    #[test]
    fn star_group_inclusion_allows_empty_map() {
        // Regression: the `*` in `{ * $$c }` was dropped when the included
        // group's entries were flattened in, so a bare `&(a: 1) => uint`
        // extension (no occurrence indicator of its own) was treated as
        // mandatory — exactly the opposite of the RFC 8610 §3.9 socket/plug
        // idiom, which requires every plug to be individually optional.
        ok(&map_val(&[]), "x = { * $$c }\n$$c //= ( &(a: 1) => uint )");
    }

    #[test]
    fn optional_group_inclusion_allows_empty_map() {
        ok(&map_val(&[]), "x = { ? $$c }\n$$c //= ( &(a: 1) => uint )");
    }

    #[test]
    fn required_group_inclusion_still_mandatory() {
        // A group-inclusion with no occurrence indicator (exactly-once) must
        // still require its entries — only zero-permitting indicators (`?`,
        // `*`, `n*m` with n absent/0) propagate optionality.
        fail(&map_val(&[]), "x = { c }\nc = ( a: uint )");
    }

    // ── RFC 8610 §3.2: an occurrence repeats a whole group ──────────────────
    //
    // Regressions for D6, D10, D11's repeating-splice residue and D12, which
    // were one defect: a flat `Vec<GrpEnt>` cannot say "repeat these entries
    // together, choosing an arm each time", so splicing a group into its
    // parent lost the occurrence indicator, every arm of a group choice but
    // the first, and the fact that the entries stand or fall together. The
    // rows below are the reproducer tables from `CBOR_CHECK_DEFECTS.md`.

    #[test]
    fn a_repetition_takes_the_whole_group_or_none_of_it() {
        // D6: `[* (int, int)]` is a concatenation of zero or more *pairs* of
        // ints, so an array of odd length cannot match however many ints it
        // holds. Flattening made it `[? int, ? int]`, which accepted `[1]`
        // and — the other direction of the same loss — rejected `[1,2,3,4]`.
        const PAIRS: &str = "a = [* (int, int)]";
        ok(&array(&[]), PAIRS);
        ok(&array(&[uint(1), uint(2)]), PAIRS);
        ok(&array(&[uint(1), uint(2), uint(3), uint(4)]), PAIRS);
        fail(&array(&[uint(1)]), PAIRS);
        fail(&array(&[uint(1), uint(2), uint(3)]), PAIRS);
    }

    #[test]
    fn each_repetition_of_a_group_choice_chooses_independently() {
        // D6's second half: §2.2.2.2 makes each repetition a fresh match of
        // the entry, so `[+ (int // tstr)]` accepts any mixture. Keeping only
        // `choices.first()` left a mandatory `int`, which rejected every row
        // here but a single int.
        const EITHER: &str = "a = [+ (int // tstr)]";
        ok(&array(&[uint(1), uint(2)]), EITHER);
        ok(&array(&[uint(1), uint(2), uint(3)]), EITHER);
        ok(&array(&[uint(1), nint(0)]), EITHER);
        ok(&array(&[text("a"), text("b")]), EITHER);
        ok(&array(&[uint(1), text("a")]), EITHER);
        // `+` is one or more, and neither arm accepts a bool.
        fail(&array(&[]), EITHER);
        fail(&array(&[bool_val(true)]), EITHER);
    }

    #[test]
    fn a_spliced_group_choice_offers_every_arm_in_a_map() {
        // D10: `g`'s second arm was discarded, so `{0:0,3:1}` — valid under
        // arm 2 — was rejected. Arms of unequal length, so one cannot be
        // mistaken for a prefix of the other.
        const G: &str = "a = { 0 => int, g }\n\
                         g = ((1 => int, ? 2 => int) // (3 => int))";
        ok(&map_val(&[(uint(0), uint(0)), (uint(1), uint(1))]), G);
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(2), uint(2))]),
            G,
        );
        ok(&map_val(&[(uint(0), uint(0)), (uint(3), uint(1))]), G);
        // The splice is exactly-once, so an arm must be taken.
        fail(&map_val(&[(uint(0), uint(0))]), G);
        fail(&map_val(&[(uint(0), uint(0)), (uint(2), uint(2))]), G);
    }

    #[test]
    fn a_spliced_group_choice_offers_every_arm_in_an_array() {
        // D10 in an array, matched by its own code path. Arm 1 is two entries
        // and arm 2 is one, so taking arm 2 also shortens the array.
        const H: &str = "b = [ 0, h ]\nh = ((int, tstr) // (bool))";
        ok(&array(&[uint(0), uint(1), text("a")]), H);
        ok(&array(&[uint(0), bool_val(true)]), H);
        fail(&array(&[uint(0), uint(1)]), H);
        fail(&array(&[uint(0), text("a"), uint(1)]), H);
    }

    #[test]
    fn a_corim_meta_group_takes_its_second_arm() {
        // D10 as `draft-ietf-rats-corim-12` writes it, with the real rule
        // names (`CORIM_REVIEW.md` §7). The same construct as the map case
        // above, kept separately because this is the shape that was found in
        // a published schema rather than one written to provoke the defect:
        // arm 2 is a bare identity claim with no `corim-meta-identity`.
        const P: &str = "p = { 1 => int, meta-group }\n\
                         meta-group = ((corim-meta-identity, ? cwt-claims-identity) \
                         // cwt-claims-identity)\n\
                         corim-meta-identity = (8 => bstr)\n\
                         cwt-claims-identity = (15 => int)\n";
        ok(
            &map_val(&[(uint(1), uint(1)), (uint(8), bytes_val(b"m"))]),
            P,
        );
        ok(
            &map_val(&[
                (uint(1), uint(1)),
                (uint(8), bytes_val(b"m")),
                (uint(15), uint(0)),
            ]),
            P,
        );
        ok(&map_val(&[(uint(1), uint(1)), (uint(15), uint(0))]), P);
    }

    #[test]
    fn an_optional_group_splice_is_all_or_nothing_in_a_map() {
        // D12: `? g` is all of `g` or none of it. `promote_optional` made the
        // entries optional one at a time, so half a repetition matched.
        const OPT: &str = "a = { 0 => int, ? g }\ng = (1 => int, 2 => int)";
        ok(&map_val(&[(uint(0), uint(0))]), OPT);
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(2), uint(2))]),
            OPT,
        );
        fail(&map_val(&[(uint(0), uint(0)), (uint(1), uint(1))]), OPT);
        fail(&map_val(&[(uint(0), uint(0)), (uint(2), uint(2))]), OPT);
    }

    #[test]
    fn an_optional_group_splice_is_all_or_nothing_in_an_array() {
        // D12 in an array. `[0,1]` is half a repetition: the `int` is there
        // and the `tstr` is not.
        const OPT: &str = "a = [ 0, ? g ]\ng = (int, tstr)";
        ok(&array(&[uint(0)]), OPT);
        ok(&array(&[uint(0), uint(1), text("a")]), OPT);
        fail(&array(&[uint(0), uint(1)]), OPT);
    }

    #[test]
    fn a_repeated_socket_splice_discriminates_three_ways() {
        // D11's residue, and the case that could not be fixed without the
        // group tree: `*` over a group choice is n *complete* repetitions,
        // each choosing a plug. Reading the splice as a concatenation of the
        // plugs or as a single choice each gets one of these three rows
        // wrong; only "a repetition of a choice" gets all three right.
        const STAR: &str = "a = { 0 => int, * $$ext }\n\
                            $$ext //= (1 => int, 2 => int)\n\
                            $$ext //= (3 => tstr, 4 => tstr)\n";
        // Zero repetitions, and one of each plug.
        ok(&map_val(&[(uint(0), uint(0))]), STAR);
        ok(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(2), uint(2))]),
            STAR,
        );
        ok(
            &map_val(&[
                (uint(0), uint(0)),
                (uint(3), text("a")),
                (uint(4), text("a")),
            ]),
            STAR,
        );
        ok(
            &map_val(&[
                (uint(0), uint(0)),
                (uint(1), uint(1)),
                (uint(2), uint(2)),
                (uint(3), text("a")),
                (uint(4), text("a")),
            ]),
            STAR,
        );
        // One entry from each plug is no repetition of either.
        fail(
            &map_val(&[(uint(0), uint(0)), (uint(1), uint(1)), (uint(4), text("a"))]),
            STAR,
        );
        // Half of plug 1 likewise.
        fail(&map_val(&[(uint(0), uint(0)), (uint(1), uint(1))]), STAR);
    }

    // ── Map-choice matching: value-mismatch reporting, unexpected keys ──────

    #[test]
    fn wildcard_value_type_mismatch_is_reported() {
        // Regression: a key matching a repeating wildcard's key pattern
        // whose value failed the wildcard's value type used to have its
        // mismatch silently discarded (truncated) instead of reported.
        fail(
            &map_val(&[(text("a"), text("wrong"))]),
            "x = { * tstr => uint }",
        );
    }

    #[test]
    fn non_repeating_type_key_does_not_suppress_unexpected_key() {
        // Regression: has_wildcard treated ANY MemberKey::Type entry (even
        // a single, non-repeating `&(name: N) => type` entry) as a
        // catch-all, suppressing "unexpected key" detection for the whole
        // map choice.
        fail(
            &map_val(&[(uint(0), text("n")), (uint(99), text("extra"))]),
            "x = { &( name: 0 ) => tstr, ? &( urlInfo: 1 ) => tstr }",
        );
    }

    #[test]
    fn genuine_wildcard_consumes_a_key_its_key_type_accepts() {
        // A wildcard covers the keys its own key type accepts. `"anything"`
        // is a `tstr`, so the entry loop consumes the pair and it never
        // reaches the unclaimed-pair sweep. (Before D5 this passed for the
        // wrong reason: the sweep ran and `has_wildcard` suppressed it.)
        ok(
            &map_val(&[(text("anything"), uint(1))]),
            "x = { * tstr => uint }",
        );
    }

    #[test]
    fn wildcard_does_not_cover_a_key_its_key_type_rejects() {
        // D5: `1` is not a `tstr`, so no entry accepts the pair and RFC 8610
        // Appendix C has no ordering of the pairs that matches the group.
        // `has_wildcard` used to forgive it because *some* unbounded
        // type-keyed entry existed in the group.
        fail(&map_val(&[(uint(1), uint(1))]), "x = { * tstr => int }");
    }

    #[test]
    fn wildcard_with_any_value_does_not_cover_a_rejected_key() {
        // D5: `any` on the value side makes no difference — it is the *key*
        // type that fails to accept `1`.
        fail(&map_val(&[(uint(1), uint(1))]), "x = { * tstr => any }");
    }

    #[test]
    fn wildcard_covers_accepted_keys_alongside_a_rejected_one() {
        // D5: the sweep must report per pair, not per group. The `tstr` key
        // is consumed by the wildcard; the `uint` key is not covered by
        // anything and is the sole reason the map fails.
        fail(
            &map_val(&[(text("ok"), uint(1)), (uint(1), uint(1))]),
            "x = { * tstr => int }",
        );
    }

    // ── Cut (RFC 8610 §3.5.4) ───────────────────────────────────────────────

    #[test]
    fn cut_locks_the_pair_into_the_entry_whose_key_matched() {
        // D4, and this is §3.5.4's own `extensible-map-example` with the
        // section's own stated outcome: "the example above no longer matches
        // the specification as modified with the cut". The key `"a"` matches
        // the cut entry, so `int` is the only value type allowed for it and
        // the wildcard may not rescue `"foo"`.
        fail(
            &map_val(&[(text("a"), text("foo"))]),
            r#"x = { ? "a" ^ => int, * tstr => any }"#,
        );
    }

    #[test]
    fn cut_entry_matches_when_its_own_value_type_is_satisfied() {
        // The lock is not a rejection: the same schema still matches when the
        // value is the `int` the cut entry asked for.
        ok(
            &map_val(&[(text("a"), uint(1))]),
            r#"x = { ? "a" ^ => int, * tstr => any }"#,
        );
    }

    #[test]
    fn a_cut_free_arrow_entry_still_lets_a_later_entry_claim_the_key() {
        // The same schema without the `^`. §3.5.4 introduces the cut because
        // this is the default, so the wildcard legitimately claims the pair
        // the `int` entry rejected.
        ok(
            &map_val(&[(text("a"), text("foo"))]),
            r#"x = { ? "a" => int, * tstr => any }"#,
        );
    }

    #[test]
    fn a_literal_colon_key_is_cut_by_construction() {
        // §3.5.4: "the ':' shortcut is actually defined to include the cut
        // semantics", so this is the cut example written the short way.
        fail(
            &map_val(&[(text("a"), text("foo"))]),
            r#"x = { ? "a": int, * tstr => any }"#,
        );
    }

    #[test]
    fn a_bareword_key_is_cut_by_construction() {
        // The same, for the bareword spelling of a `:` key — by far the most
        // common way a cut reaches a real schema.
        fail(
            &map_val(&[(text("a"), text("foo"))]),
            "x = { ? a: int, * tstr => any }",
        );
    }

    #[test]
    fn a_cut_does_not_reach_back_to_an_earlier_entry() {
        // §3.5.4 scopes the lock to "later entries in the group of the map".
        // The cut-free `tstr => tstr` entry comes first and claims the pair,
        // so the cut entry behind it never sees the key and never fires.
        ok(
            &map_val(&[(text("a"), text("foo"))]),
            r#"x = { ? tstr => tstr, ? "a" ^ => int }"#,
        );
    }

    #[test]
    fn a_caret_inside_a_key_type_does_not_lock_the_pair() {
        // The cut flag is taken from the member key's source text, and
        // `.regexp`'s anchor puts a `^` in it without being the cut operator.
        // The entry is cut-free, so the wildcard still claims the pair the
        // `int` entry rejected — see `parser::tests`, where the flag is pinned
        // directly. (`.regexp` itself is not enforced, so the key type here
        // accepts every `tstr`.)
        ok(
            &map_val(&[(text("abc"), text("foo"))]),
            r#"x = { ? tstr .regexp "^a" => int, * tstr => any }"#,
        );
    }

    // ── `.cbor` / `.cborseq` (RFC 8610 §3.8.4) ──────────────────────────────

    #[test]
    fn cbor_control_valid_nested_matches() {
        ok(&bytes_val(&uint(42)), "x = bstr .cbor uint");
    }

    #[test]
    fn cbor_control_invalid_nested_mismatches() {
        fail(&bytes_val(&text("hi")), "x = bstr .cbor uint");
    }

    #[test]
    fn cbor_control_invalid_outer_bytes_reported_not_panic() {
        // 0xff alone (major type 7, additional info 31) is not a valid
        // standalone CBOR item — must be reported as a mismatch, not panic.
        fail(&bytes_val(&[0xff]), "x = bstr .cbor uint");
    }

    #[test]
    fn cborseq_control_zero_elements_ok() {
        ok(&bytes_val(&[]), "x = bstr .cborseq [* uint]");
    }

    #[test]
    fn cborseq_control_one_element_ok() {
        ok(&bytes_val(&uint(7)), "x = bstr .cborseq [* uint]");
    }

    #[test]
    fn cborseq_control_n_elements_ok() {
        let mut content = uint(1);
        content.extend(uint(2));
        content.extend(uint(3));
        ok(&bytes_val(&content), "x = bstr .cborseq [* uint]");
    }

    #[test]
    fn cborseq_control_fixed_shape_ok() {
        let mut content = uint(1);
        content.extend(text("two"));
        ok(&bytes_val(&content), "x = bstr .cborseq [uint, tstr]");
    }

    #[test]
    fn cborseq_control_element_mismatch_fails() {
        let mut content = uint(1);
        content.extend(text("nope"));
        fail(&bytes_val(&content), "x = bstr .cborseq [* uint]");
    }

    #[test]
    fn cborseq_control_invalid_bytes_reported_not_panic() {
        fail(&bytes_val(&[0xff]), "x = bstr .cborseq [* uint]");
    }

    // ── Control operators unimplemented at check time (Stage 1 findings) ──
    //
    // `check_constraint`'s `ConstraintOp::Control(op)` match falls through to
    // a silent `_ => {}` for any operator not in its explicit list. `.and`/
    // `.within`/`.bits`/`.default` are fixed — see below. `.regexp` is
    // deliberately, permanently unenforced here pending a mature XSD-regex
    // crate — see `regexp_control_is_deliberately_unenforced` below.

    #[test]
    fn and_control_is_enforced() {
        // RFC 8610 §3.8.5: `.and` requires the value to match BOTH the
        // target (`uint`) and the controller (`0..5`) — this is the
        // intersection semantics. 10 is a `uint` but is outside `0..5`, so a
        // conformant implementation must reject it.
        //
        // STAGE 1 FINDING (fixed): `check_constraint` now checks the value
        // against the controller type for `.and`/`.within` in addition to
        // the target type.
        fail(&uint(10), "x = uint .and (0..5)");
        ok(&uint(3), "x = uint .and (0..5)");
    }

    #[test]
    fn within_control_is_enforced() {
        // RFC 8610 §3.8.5: `.within` has identical formal semantics to
        // `.and` (intersection); same fix as `and_control_is_enforced`.
        fail(&uint(10), "x = uint .within (0..5)");
        ok(&uint(3), "x = uint .within (0..5)");
    }

    #[test]
    fn bits_control_is_enforced_on_bytestring() {
        // RFC 8610 §3.8.2: `.bits` on a byte string restricts which bit
        // positions may be set. Byte 0x20 sets bit 5, which is not in the
        // enumerated set {0, 1} for `flag-bits`, so a conformant
        // implementation must reject it.
        fail(
            &bytes_val(&[0x20]),
            "x = bstr .bits flag-bits\nflag-bits = &(a: 0, b: 1)",
        );
        // Byte 0x03 sets bits 0 and 1, both in the enumerated set.
        ok(
            &bytes_val(&[0x03]),
            "x = bstr .bits flag-bits\nflag-bits = &(a: 0, b: 1)",
        );
    }

    #[test]
    fn bits_control_is_enforced_on_uint() {
        // RFC 8610 §3.8.2, `rwxbits` example: on an unsigned integer, every
        // set bit's position must be named by the controller type. Bit 0
        // (value 1) is not in the enumerated set {r:2, w:1}.
        fail(&uint(1), "x = uint .bits rwx\nrwx = &(r: 2, w: 1)");
        ok(&uint(6), "x = uint .bits rwx\nrwx = &(r: 2, w: 1)");
    }

    #[test]
    fn regexp_control_is_deliberately_unenforced() {
        // RFC 8610 §3.8.3: `.regexp` requires the text string to match the
        // given XSD regular expression. "abc" does not match `^[0-9]+$`, so
        // a conformant implementation would reject it — but no XSD-conformant
        // regex engine is mature enough in the Rust ecosystem to depend on
        // (Stage 1 Finding 4, deferred by human ruling 2026-08-08). The
        // validator now warns on every `.regexp` usage instead (see
        // `validator.rs::warning_regexp_not_enforced`), and codegen emits a
        // "// TODO: implement regex matching" comment — but this checker
        // still cannot verify the match, so it passes by design.
        ok(&text("abc"), "x = tstr .regexp \"^[0-9]+$\"");
    }

    #[test]
    fn default_control_rejects_value_equal_to_default() {
        // RFC 8610 §3.8.6: `.default` implies a `.ne` against the default
        // value (the default is meant to be omitted from the wire, not
        // sent explicitly equal to itself). Sending 0 against
        // `uint .default 0` must therefore fail (Stage 1 Finding 2, fixed).
        fail(&uint(0), "x = uint .default 0");
        // Any other value is unaffected by the `.default` control.
        ok(&uint(1), "x = uint .default 0");
    }

    /// RFC 8610 §3.8.6's own worked example, verbatim (`timer`), against a
    /// stress-test comparison against Rust `cddl`, the Ruby `cddl` gem, and
    /// Python `cddl_verifier` (documented in `CDDL_STRESS_TEST.md`,
    /// Divergence 14) which found all three wrongly accept a
    /// `displayed-step` explicitly sent equal to its default (1) — only
    /// `tps_cddl` and `@cbortech/cbor` correctly reject it. This locks in
    /// the correct behaviour for the full worked example, not just the bare
    /// `.default` case above: omitted key, present-and-non-default, and the
    /// two rejection cases (equal to default; present but failing `.gt 0`).
    #[test]
    fn default_control_rfc_worked_example_timer() {
        const SCHEMA: &str =
            "x = timer\ntimer = { time: uint, ? displayed-step: (number .gt 0) .default 1 }";

        // Key omitted entirely — the conformant, expected wire form.
        ok(&map_val(&[(text("time"), uint(5))]), SCHEMA);

        // Present, non-default, satisfies `.gt 0`.
        ok(
            &map_val(&[(text("time"), uint(5)), (text("displayed-step"), uint(2))]),
            SCHEMA,
        );

        // Present and equal to the default — the implied `.ne` must reject this.
        fail(
            &map_val(&[(text("time"), uint(5)), (text("displayed-step"), uint(1))]),
            SCHEMA,
        );

        // Present but fails the base `.gt 0` constraint.
        fail(
            &map_val(&[(text("time"), uint(5)), (text("displayed-step"), uint(0))]),
            SCHEMA,
        );
    }

    // ── Non-literal tag numbers (RFC 9682 §3.2) unenforced at check time ──

    #[test]
    fn non_literal_tag_number_range_is_enforced() {
        // RFC 9682 §3.2 defines `#6.<type>(...)` where the head-number can
        // be a type expression (e.g. a range) rather than a literal.
        //
        // STAGE 1 FINDING (fixed): `match_tagged` now checks the actual tag
        // value against the head-number type when it is
        // `HeadNumber::Type(_)`. Tag 5 is outside the declared `100..200`
        // range and is rejected; tag 150 is within range and accepted.
        let cfg = Config::all();
        let schema_src = "x = #6.<tagrange>(uint)\ntagrange = 100..200";

        let bad_cbor = {
            let mut v = vec![0xc5]; // tag(5), one-byte tag encoding
            v.extend_from_slice(&uint(1));
            v
        };
        let m = check_cbor(&bad_cbor, &schema(schema_src), None, &cfg)
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert!(
            !m.is_empty(),
            "tag 5 is outside `tagrange = 100..200` and must be rejected"
        );

        let good_cbor = {
            let mut v = vec![0xd8, 150u8]; // tag(150), two-byte tag encoding
            v.extend_from_slice(&uint(1));
            v
        };
        let m = check_cbor(&good_cbor, &schema(schema_src), None, &cfg)
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert!(
            m.is_empty(),
            "tag 150 is within `tagrange = 100..200` and should be accepted; got: {m:#?}"
        );
    }

    // ── Generic instantiation (RFC 8610 §3.10) ────────────────────────────

    /// RFC 8610 §3.10: `pair<a, b> = [a, b]` with usage `pair<uint, tstr>`
    /// binds `a = uint`, `b = tstr` and checks the array positionally
    /// against those bound types.
    ///
    /// STAGE 1 FINDING (fixed): `match_type2` used to treat any
    /// `Type2::Typename` with `args.is_some()` (i.e. any generic
    /// instantiation) as `any`, so a value that violates the bound types
    /// was wrongly accepted. `match_generic_instantiation` now binds the
    /// generic parameters to the supplied arguments and substitutes them
    /// throughout the rule body before matching.
    #[test]
    fn generic_instantiation_type_args_are_checked() {
        fail(
            &array(&[text("x"), text("a")]),
            "x = pair<uint,tstr>\npair<a,b> = [a,b]",
        );
        ok(
            &array(&[uint(1), text("a")]),
            "x = pair<uint,tstr>\npair<a,b> = [a,b]",
        );
    }

    // ── Recursion (RFC 8610 §3.1, Appendix C) ─────────────────────────────

    /// D8 (fixed): `in_progress` is keyed on `(rule name, data position)`, so
    /// a recursive reference reached by descending into the data is matched
    /// rather than waved through as `any`. Appendix C requires every array
    /// element to be matched and §3.1 places no limit on recursion.
    #[test]
    fn a_recursive_reference_constrains_every_element() {
        const S: &str = "a = [any, * a]";
        // Each trailing element must match `a` in its turn, i.e. be an array.
        fail(&array(&[uint(1), uint(2)]), S);
        fail(&array(&[uint(1), uint(2), uint(3)]), S);
        fail(&array(&[uint(1), text("a")]), S);
        // One element matches `any` and leaves nothing to recurse on.
        ok(&array(&[uint(1)]), S);
        // Here the recursion is satisfied, by an element that is an array.
        ok(&array(&[uint(1), array(&[uint(2)])]), S);
    }

    /// The same, reached through mutual recursion rather than directly.
    #[test]
    fn mutual_recursion_constrains_the_same_way() {
        const S: &str = "a = [* b]\nb = [* a]";
        fail(&array(&[array(&[uint(1)]), array(&[uint(2)])]), S);
        ok(&array(&[]), S);
        ok(&array(&[array(&[array(&[])])]), S);
    }

    /// A cycle that consumes nothing has no verdict to reach, and this matcher
    /// has no third verdict to report it with: returning without a mismatch is
    /// how it says "matches". So an undecidable cycle is reported rather than
    /// quietly validating everything.
    #[test]
    fn a_cycle_at_the_same_position_is_reported_not_accepted() {
        let m = check(&uint(1), "a = b\nb = a");
        assert!(
            m.iter()
                .any(|x| x.got.contains("unresolvable schema recursion")),
            "expected the cycle to be reported, got {m:#?}"
        );
    }

    /// The same cycle as one arm of a type choice: the other arm decides, and
    /// the cyclic arm neither rescues an item that arm rejects nor blocks one
    /// it accepts. Before the fix the cyclic arm matched everything, so
    /// `a = a / int` accepted every data item there is.
    #[test]
    fn a_cyclic_arm_of_a_type_choice_decides_nothing() {
        ok(&uint(1), "a = a / int");
        fail(&text("x"), "a = a / int");
    }

    /// STAGE 3 FINDING 5 (fixed): a schema with a long chain of distinct
    /// alias rules (`a0 = a1`, `a1 = a2`, ...) recurses once per rule via
    /// `match_rule_name`, with nothing repeated for `in_progress` to catch
    /// and no CBOR nesting to bound it. `MAX_MATCH_DEPTH` now caps this
    /// independently of `tps_minicbor`'s own CBOR-nesting depth limit,
    /// reporting a mismatch instead of overflowing the stack.
    #[test]
    fn long_alias_chain_past_depth_limit_is_reported_not_stack_overflow() {
        let mut src = String::new();
        for i in 0..500 {
            src.push_str(&format!("a{i} = a{}\n", i + 1));
        }
        src.push_str("a500 = uint\n");
        fail(&uint(1), &src);
    }

    /// Same alias-chain shape, but short enough to stay under
    /// `MAX_MATCH_DEPTH` — must still match successfully.
    #[test]
    fn short_alias_chain_under_depth_limit_still_matches() {
        let mut src = String::new();
        for i in 0..10 {
            src.push_str(&format!("a{i} = a{}\n", i + 1));
        }
        src.push_str("a10 = uint\n");
        ok(&uint(1), &src);
    }

    /// STAGE 3 FINDING 4 (fixed): `match_generic_instantiation` recurses
    /// into `match_type`/`match_array_group`/`match_map_group` without ever
    /// routing back through `match_rule_name`'s own `MAX_MATCH_DEPTH`
    /// check, so a long chain of distinct *generic* alias rules
    /// (`w0<a> = uint`, `w1<a> = w0<a>`, ...) previously recursed
    /// unboundedly and stack-overflowed — confirmed live at n=1000 before
    /// this fix (n=100 also overflowed once the top-level rule itself is a
    /// generic instantiation, since `match_generic_instantiation` is the
    /// very first frame and never bumped `depth` at all).
    /// `match_generic_instantiation` now checks/increments `depth` itself,
    /// independent of and identical to `match_rule_name`'s cap. `w0`'s body
    /// deliberately ignores its own parameter (`uint`, not `a`) since
    /// substituting a bound parameter into a *nested* generic argument list
    /// is a separately-documented, unrelated limitation of
    /// `substitute_generic_type2` (see its doc comment in `ast.rs`) — this
    /// test targets the recursion depth alone.
    #[test]
    fn long_generic_alias_chain_past_depth_limit_is_reported_not_stack_overflow() {
        let mut src = String::from("x = w499<uint>\nw0<a> = uint\n");
        for i in 1..500 {
            src.push_str(&format!("w{i}<a> = w{}<a>\n", i - 1));
        }
        fail(&uint(1), &src);
    }

    /// Same generic-alias-chain shape, but short enough to stay under
    /// `MAX_MATCH_DEPTH` — must still match successfully.
    #[test]
    fn short_generic_alias_chain_under_depth_limit_still_matches() {
        let mut src = String::from("x = w9<uint>\nw0<a> = uint\n");
        for i in 1..10 {
            src.push_str(&format!("w{i}<a> = w{}<a>\n", i - 1));
        }
        ok(&uint(1), &src);
    }

    /// `substitute_generic_type2` used to leave nested generic
    /// instantiations untouched (`_ => t2.clone()` in `ast.rs`), so a
    /// generic rule's own parameter passed as an argument to *another*
    /// generic instantiation inside its body — e.g. `Outer<C> =
    /// Wrapped<C>` — was never substituted. `Wrapped` then saw a literal,
    /// unresolved reference to `C` (not the caller's bound type), which
    /// `find_rules` failed to resolve, silently falling through to "any"
    /// instead of enforcing `Wrapped`'s constraint (`.size (5..10)`).
    /// Found via `CDDL_STRESS_TEST.md`'s external-tool comparison work,
    /// while building fixtures resembling RFC 9711's nested `JC<...>`/
    /// `CBOR-ONLY<...>` generic pattern.
    #[test]
    fn nested_generic_instantiation_substitutes_outer_binding() {
        const SCHEMA: &str = "x = Outer<bstr>\nWrapped<a> = a .size (5..10)\nOuter<c> = Wrapped<c>";
        fail(&bytes_val(&[0u8; 3]), SCHEMA);
        ok(&bytes_val(&[0u8; 7]), SCHEMA);
        fail(&bytes_val(&[0u8; 12]), SCHEMA);
    }

    /// A start rule naming a rule the schema does not define used to be
    /// reported as `expected: "a non-empty CDDL schema", got: "empty
    /// schema"` — the same message an actually-empty schema gets, because
    /// `resolve_root` returns `None` for both and the caller could not tell
    /// them apart. The message is at its most misleading when the schema is
    /// largest: a mistyped start rule against a 254-rule merged module set
    /// reads as though nothing parsed at all. Both cases must now name what
    /// they actually found.
    #[test]
    fn an_unknown_start_rule_is_not_reported_as_an_empty_schema() {
        let cddl = schema("x = uint\ny = tstr");
        let m = check_cbor(&uint(1), &cddl, Some("z"), &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert_eq!(m.len(), 1, "expected exactly one mismatch, got {m:#?}");
        assert_eq!(m[0].expected, "a rule named `z`");
        assert_eq!(m[0].got, "a schema defining 2 rules, none of them `z`");
    }

    /// The pluralisation and count are part of the message's value: it tells
    /// the user the schema did load, and how much of it, which is the fact
    /// that distinguishes a typo from a failed include.
    #[test]
    fn an_unknown_start_rule_against_a_single_rule_schema_reads_correctly() {
        let cddl = schema("x = uint");
        let m = check_cbor(&uint(1), &cddl, Some("nope"), &Config::strict())
            .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
        assert_eq!(m.len(), 1, "expected exactly one mismatch, got {m:#?}");
        assert_eq!(m[0].got, "a schema defining 1 rule, none of them `nope`");
    }

    // ── RFC 8610 Appendix D: the prelude is read, not tabulated ───────────
    //
    // D9. Appendix D is normative CDDL and `validator::PRELUDE` carries it
    // verbatim, so these names are matched by resolving those rules.
    // `match_prelude` keeps only the names Appendix D itself writes as a bare
    // major type. There was no test here before the fix — the corpus had
    // `#6.0(tstr)` and never `tdate`, and the unit tests had neither — which is
    // how a wrong second copy of a published table survived three phases.

    /// Direction 1: the tag number was checked and the content never was, and
    /// `tdate` and `time` shared one arm, so each accepted the other's tag.
    #[test]
    fn a_prelude_tag_name_constrains_its_content_too() {
        // tdate = #6.0(tstr)
        ok(&tagged(0, text("2013-03-21")), "a = tdate");
        fail(&tagged(0, uint(1363896240)), "a = tdate");
        fail(&tagged(1, uint(1363896240)), "a = tdate");
        // time = #6.1(number)
        ok(&tagged(1, uint(1363896240)), "a = time");
        fail(&tagged(1, text("2013-03-21")), "a = time");
        fail(&tagged(0, text("2013-03-21")), "a = time");
    }

    /// Direction 1 again, over the bignum names, where the content type is the
    /// whole of what distinguishes a bignum from any other tag 2.
    #[test]
    fn a_bignum_name_requires_the_byte_string_appendix_d_gives_it() {
        for name in ["biguint", "bigint", "integer", "unsigned"] {
            let src = format!("a = {name}");
            ok(&tagged(2, bytes_val(&[0x01])), &src);
            fail(&tagged(2, text("x")), &src);
        }
        // `bignint` is tag 3, and the two are not interchangeable.
        ok(&tagged(3, bytes_val(&[0x01])), "a = bignint");
        fail(&tagged(3, bytes_val(&[0x01])), "a = biguint");
        // The choices over them keep their untagged arms: `integer = int /
        // bigint`, `unsigned = uint / biguint`.
        ok(&nint(0), "a = integer");
        ok(&uint(1), "a = unsigned");
        fail(&nint(0), "a = unsigned");
    }

    /// Direction 2: seven names were absent from the table, so a schema that
    /// used one was reported as an `undefined rule` — the validator accepting
    /// the same document, since it loads every prelude name.
    #[test]
    fn the_names_the_table_omitted_resolve_through_appendix_d() {
        ok(&tagged(4, array(&[uint(0), uint(1)])), "a = decfrac");
        ok(&tagged(5, array(&[uint(0), uint(1)])), "a = bigfloat");
        ok(&tagged(21, uint(1)), "a = eb64url");
        ok(&tagged(22, uint(1)), "a = eb64legacy");
        ok(&tagged(23, uint(1)), "a = eb16");
        ok(&[0xf9, 0x3c, 0x00], "a = float16-32"); // 1.0_f16
        ok(&[0xfa, 0x3f, 0x80, 0x00, 0x00], "a = float32-64"); // 1.0_f32
        // Resolving the name is not the same as accepting anything under it:
        // `decfrac`'s content is `[e10: int, m: integer]`.
        fail(&tagged(4, uint(0)), "a = decfrac");
        fail(&tagged(4, array(&[text("x"), uint(1)])), "a = decfrac");
        fail(&[0xfb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0], "a = float16-32"); // 1.0_f64
    }

    /// Direction 3: the table held the tag's *content* type where the name
    /// denotes the tag, so both verdicts were inverted at once.
    #[test]
    fn a_tag_named_prelude_type_is_the_tag_and_not_its_content() {
        ok(&tagged(32, text("http://a.com")), "a = uri");
        fail(&text("http://a.com"), "a = uri");
        for (name, tag) in [
            ("b64url", 33u64),
            ("b64legacy", 34),
            ("regexp", 35),
            ("mime-message", 36),
        ] {
            let src = format!("a = {name}");
            ok(&tagged(tag, text("aa")), &src);
            fail(&text("aa"), &src);
        }
        ok(&tagged(24, bytes_val(&[0xa1])), "a = encoded-cbor");
        fail(&bytes_val(&[0xa1]), "a = encoded-cbor");
        // `cbor-any = #6.55799(any)`: the tag is the whole constraint, and the
        // old table — which looked for a byte string — rejected the tagged form
        // and most untagged ones alike.
        ok(&tagged(55799, uint(1)), "a = cbor-any");
        fail(&uint(1), "a = cbor-any");
    }

    /// RFC 9581's `(4: ~decfrac)`, which is the construct that made this worth
    /// writing up: it needs Direction 2's missing name and §3.7's unwrapping of
    /// a tag at the same time.
    #[test]
    fn rfc_9581_unwraps_a_prelude_tag_name() {
        ok(
            &map_val(&[(uint(4), array(&[uint(0), uint(1)]))]),
            "a = { 4: ~decfrac }",
        );
        // Unwrapped means the tag is gone, not that the content is unchecked.
        fail(&map_val(&[(uint(4), uint(0))]), "a = { 4: ~decfrac }");
        fail(
            &map_val(&[(uint(4), tagged(4, array(&[uint(0), uint(1)])))]),
            "a = { 4: ~decfrac }",
        );
    }

    /// The document is consulted first, so a document rule of a prelude name
    /// shadows it rather than being merged with it.
    #[test]
    fn a_document_definition_shadows_the_prelude() {
        ok(&uint(1), "a = tdate\ntdate = int");
        fail(&tagged(0, text("2013-03-21")), "a = tdate\ntdate = int");
    }

    /// The prelude fallback resolves prelude names and nothing else: a name
    /// that is in neither the document nor Appendix D is still undefined, and
    /// still says so.
    #[test]
    fn a_name_in_neither_the_document_nor_the_prelude_is_undefined() {
        let m = check(&uint(1), "a = nosuchname");
        assert_eq!(m.len(), 1, "expected exactly one mismatch, got {m:#?}");
        assert_eq!(m[0].got, "undefined rule");
    }

    /// A genuinely empty schema keeps the original message, whether or not a
    /// start rule was named — there is nothing more specific to say.
    #[test]
    fn an_empty_schema_is_still_reported_as_an_empty_schema() {
        let cddl = schema("");
        for root in [None, Some("x")] {
            let m = check_cbor(&uint(1), &cddl, root, &Config::strict())
                .unwrap_or_else(|e| panic!("CBOR decode error: {e}"));
            assert_eq!(m.len(), 1, "expected exactly one mismatch, got {m:#?}");
            assert_eq!(m[0].expected, "a non-empty CDDL schema");
            assert_eq!(m[0].got, "empty schema");
        }
    }
}
