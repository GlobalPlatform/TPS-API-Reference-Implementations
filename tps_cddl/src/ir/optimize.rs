/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Semantics-preserving optimizations: O1, O2, O4, O8, O9, O10.
//!
//! Every pass in this module preserves the set of data items a schema matches,
//! and does so *regardless of how the open questions in
//! `CDDL_IR_DESIGN.md` §12 are settled*. That is the whole reason they are a
//! phase of their own: the determinizing passes (O3, O5–O7) have to know
//! whether map matching is ordered, whether a cut scopes through a group
//! choice, and whether a repetition may backtrack, and those are questions for
//! the CDDL working group. Nothing here needs an answer to any of them.
//!
//! # The two places that is not quite the whole truth
//!
//! Two passes change a *verdict* the interpreter would reach, and both change
//! it from a caveated guess to the right answer:
//!
//! * **O1 on a computed literal.** `a = (1 .plus 1)` matches the data item `1`
//!   under `ir::interp`, because the interpreter enforces only the target and
//!   records a [`Caveat::ComputedLiteral`](crate::ir::interp). After folding it
//!   matches `2`, which is what RFC 9165 §2.1 says. The interpreter's answer
//!   was labelled uncertain; this one is not.
//! * **O4 on a resolved `.feature`.** RFC 9165 §4 makes a disabled feature's
//!   type match nothing, and the interpreter cannot know which features are
//!   enabled, so it enforces only the target and records a
//!   `Caveat::UnsupportedControl`. Given a manifest, O4 decides it.
//!
//! So the Phase 3 gate is *verdicts unchanged where Phase 2's verdict was
//! exact*, with the stronger claim that optimization only ever removes caveats
//! and settles previously-undecided verdicts. A verdict that flips from exact
//! to exact is a bug, and `tests/ir_optimize.rs` is what asserts it.
//!
//! # Two rewrites that look sound and are not
//!
//! Both are recorded here because both were tried.
//!
//! **Dropping an unsatisfiable optional entry that carries a cut.** Given
//! `{? a: <unsatisfiable> ^, * tstr => any}`, the entry can never match, so it
//! looks removable. It is not: RFC 8610 §3.5.4 makes the cut fire when the
//! *key* matches, so `{"a": 1}` is rejected before the drop and accepted after
//! it, the wildcard having caught the key. Without the cut the drop is sound,
//! because Appendix C requires every pair to be matched either way.
//!
//! **Hash-consing a group choice that differs only in provenance.** Nodes carry
//! no provenance, so merging two structurally identical nodes is free. An
//! [`Entry`] carries a [`ProvId`](crate::ir::ProvId), and
//! §7.3's diagnostic requirement is that every entry can be traced to the text
//! that produced it. So entries and choices are merged only on *full*
//! equality, provenance included, and the pass reports a lower share count
//! than a provenance-blind one would. That is the price of the diagnostic, paid
//! deliberately.
//!
//! See `CDDL_IR_DESIGN.md` §10 and §14 Phase 3.

use std::collections::HashMap;

use crate::feature_manifest::FeatureManifest;
use crate::ir::Schema;
use crate::ir::facts::{FieldPlan, Plans, Presence, Repeat};
use crate::ir::node::{
    ChoiceId, CtlOp, Entry, EntryBody, Group, GroupChoice, GroupId, HeadSel, Key, Lit, LitId, Node,
    NodeId, Occur, RuleBody, RuleId,
};

/// Which optimizations to run, and with what budgets.
///
/// Every flag defaults to on. The flags exist so that the pass-isolation gate
/// can run the suite with each pass individually disabled: a pass whose
/// correctness depends on another having run first is a pass whose correctness
/// nobody can state, and turning them off one at a time is how that is found.
#[derive(Debug, Clone)]
pub struct OptOptions {
    /// O1 — evaluate `.plus`, `.cat`, and `.det` at schema-compile time.
    pub fold_constants: bool,
    /// O2 — collapse nested type choices, drop duplicate arms, unwrap
    /// singletons.
    pub flatten_choices: bool,
    /// O4 — remove branches no data item can take.
    pub eliminate_dead: bool,
    /// O8 — replace a reference to a small, non-recursive rule with its body.
    pub inline: bool,
    /// O9 — point every reference at one representative of each structurally
    /// identical subtree.
    pub hash_cons: bool,
    /// O10 — plan each group entry's decoded field.
    pub plan_layout: bool,
    /// The largest subtree O8 will inline when a rule has more than one
    /// reference. A single-reference rule is inlined whatever its size, because
    /// doing so cannot grow the schema.
    pub inline_max_nodes: u32,
    /// Which build-time features are enabled, for O4's `.feature` resolution.
    ///
    /// `None` means no manifest was supplied, and an unresolved feature leaves
    /// its branch in place. That is not the same as a manifest that omits the
    /// name: [`FeatureManifest::resolve`] answers `None` for an unconfigured
    /// name too, and both readings have to leave the branch alone, because
    /// "not mentioned" is not "disabled".
    pub features: Option<FeatureManifest>,
    /// How many times the driver will re-run the pass set while it keeps
    /// changing the schema.
    ///
    /// A bound rather than a fixpoint. The passes do reach one — each either
    /// removes a node or redirects a handle to a strictly lower one — but a
    /// compiler that loops on a pathological input is worse than one that stops
    /// optimizing, and [`OptStats::rounds`] reports when the bound was reached.
    pub max_rounds: u32,
}

impl Default for OptOptions {
    fn default() -> Self {
        Self {
            fold_constants: true,
            flatten_choices: true,
            eliminate_dead: true,
            inline: true,
            hash_cons: true,
            plan_layout: true,
            inline_max_nodes: 8,
            features: None,
            max_rounds: 4,
        }
    }
}

impl OptOptions {
    /// Every optimization off, for the pass-isolation gate's baseline.
    pub fn none() -> Self {
        Self {
            fold_constants: false,
            flatten_choices: false,
            eliminate_dead: false,
            inline: false,
            hash_cons: false,
            plan_layout: false,
            ..Self::default()
        }
    }
}

/// What the optimizer did, for reporting and for tests that need to know a pass
/// actually fired rather than silently doing nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptStats {
    /// O1 — control nodes replaced by their computed literal.
    pub folded: u32,
    /// O2 — nested choices spliced into their parent.
    pub choices_flattened: u32,
    /// O2 — duplicate arms dropped.
    pub arms_deduped: u32,
    /// O2 — single-arm choices replaced by the arm.
    pub choices_unwrapped: u32,
    /// O4 — `.feature` control nodes resolved against the manifest.
    pub features_resolved: u32,
    /// O4 — unsatisfiable type-choice arms removed.
    pub arms_removed: u32,
    /// O4 — unsatisfiable optional entries removed.
    pub entries_removed: u32,
    /// O4 — unsatisfiable group choices removed.
    pub group_choices_removed: u32,
    /// O8 — references replaced by the referent's body.
    pub refs_inlined: u32,
    /// O9 — node handles redirected to a representative.
    pub nodes_shared: u32,
    /// O9 — group handles redirected to a representative.
    pub groups_shared: u32,
    /// O9 — group-choice handles redirected to a representative.
    pub choices_shared: u32,
    /// How many driver rounds ran.
    pub rounds: u32,
    /// Whether the driver stopped because it hit [`OptOptions::max_rounds`]
    /// rather than because the schema stopped changing.
    pub hit_round_limit: bool,
}

/// The optimizer's output.
///
/// The plans are returned rather than stored on the [`Schema`] deliberately.
/// §7.2.1 promises that lowering's output is canonical and diffable; a schema
/// that also carried whichever plans happened to have been computed would make
/// its serialized form depend on which optimizations ran, which is the property
/// that promise exists to rule out.
#[derive(Debug, Clone, Default)]
pub struct OptimizeResult {
    /// What each pass did.
    pub stats: OptStats,
    /// O10's field plans, empty if O10 did not run.
    pub plans: Plans,
}

/// Run the semantics-preserving optimizations over `schema` in place.
///
/// Leaves `schema`'s facts valid on return, so a caller can read them without
/// a further [`analyse`](fn@crate::ir::analyse) call.
pub fn optimize(schema: &mut Schema, options: &OptOptions) -> OptimizeResult {
    let mut stats = OptStats::default();

    for round in 0..options.max_rounds {
        let mut changed = false;

        // O1 first: folding a computed literal is what gives A2 and A3
        // something to narrow, and narrowing is what lets O4 prove a branch
        // dead. Running them the other way round would need a second round to
        // reach the same place.
        if options.fold_constants {
            changed |= fold_constants(schema, &mut stats);
        }
        if options.flatten_choices {
            changed |= flatten_choices(schema, &mut stats);
        }
        if options.eliminate_dead {
            ensure_facts(schema);
            changed |= eliminate_dead(schema, options, &mut stats);
        }
        if options.inline {
            ensure_facts(schema);
            changed |= inline_refs(schema, options, &mut stats);
        }
        if options.hash_cons {
            changed |= hash_cons(schema, &mut stats);
        }

        stats.rounds = round + 1;
        if !changed {
            break;
        }
        if round + 1 == options.max_rounds {
            stats.hit_round_limit = true;
        }
    }

    ensure_facts(schema);
    let plans = if options.plan_layout {
        plan_layout(schema)
    } else {
        Plans::default()
    };
    OptimizeResult { stats, plans }
}

/// Recompute facts if a rewrite invalidated them.
///
/// Called before every pass that reads a fact rather than once per round,
/// because the whole point of [`Facts::invalidate`](crate::ir::Facts::invalidate)
/// being blunt is that no pass may read a fact a sibling pass has stale.
fn ensure_facts(schema: &mut Schema) {
    if !schema.facts().is_computed() {
        crate::ir::analyse::analyse(schema);
    }
}

// ─── O1: constant folding ─────────────────────────────────────────────────────

/// Evaluate `.plus`, `.cat`, and `.det` where both operands are literals.
///
/// The other three operators the design lists under O1 are deliberately not
/// here. `.size` and `.bits` are *representation* predicates
/// ([`CtlClass::ReprPredicate`](crate::ir::CtlClass)), and the design's
/// `SizeBounds`/`BitMask` forms are structures nothing in Phase 3 reads;
/// turning `uint .size 2` into `0..65536` is a rewrite that would have to be
/// justified against an encoder, and Phase 5 is where one exists. Range
/// normalization is likewise left to A3, which already computes the normalized
/// form as a fact without destroying the written one.
fn fold_constants(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let mut folded = Vec::new();
    for i in 0..schema.node_count() {
        let id = NodeId(i as u32);
        let Some(Node::Control {
            op,
            target,
            controller,
        }) = schema.node(id)
        else {
            continue;
        };
        if !matches!(op, CtlOp::Plus | CtlOp::Cat | CtlOp::Det) {
            continue;
        }
        let (Some(t), Some(c)) = (literal_at(schema, *target), literal_at(schema, *controller))
        else {
            continue;
        };
        let value = match op {
            CtlOp::Plus => fold_plus(t, c),
            CtlOp::Cat => fold_cat(schema, t, c, false),
            CtlOp::Det => fold_cat(schema, t, c, true),
            _ => None,
        };
        if let Some(value) = value {
            folded.push((id, value));
        }
    }
    if folded.is_empty() {
        return false;
    }
    for (id, value) in folded {
        // Interning happens here rather than in the loop above because
        // `intern_*` needs `&mut Schema` while the scan holds `&Schema`.
        let lit = match value {
            Folded::Lit(lit) => schema.intern_lit(lit),
            Folded::Text(bytes) => match String::from_utf8(bytes) {
                Ok(s) => schema.intern_text(&s),
                // RFC 9165 §2.2: a text-string result "MUST be valid UTF-8".
                // One that is not is an error in the schema, and leaving the
                // control node unfolded is what lets `validate` report it
                // against the operator the author wrote.
                Err(_) => continue,
            },
            Folded::Bytes(bytes) => schema.intern_bytes(&bytes),
        };
        if schema.replace_node(id, Node::Lit(lit)) {
            stats.folded = stats.folded.saturating_add(1);
        }
    }
    true
}

/// A folded value, before it has been interned.
enum Folded {
    Lit(Lit),
    Text(Vec<u8>),
    Bytes(Vec<u8>),
}

/// The literal `id` denotes, following reference chains.
fn literal_at(schema: &Schema, id: NodeId) -> Option<Lit> {
    match schema.resolve(id)? {
        (_, Node::Lit(lit)) => schema.lit(*lit),
        _ => None,
    }
}

/// RFC 9165 §2.1 `.plus`.
///
/// "The target and controller both MUST be numeric. If the target is a
/// floating point number and the controller an integer number, or vice versa,
/// the sum is converted into the type of the target; converting from a
/// floating point number to an integer selects its floor."
///
/// A non-numeric operand, or a sum that leaves the range of the target's type,
/// answers `None` and leaves the node alone — the first because it is a schema
/// error for `validate` to report, the second because a wrapped or saturated
/// literal would be a silently wrong answer.
fn fold_plus(target: Lit, controller: Lit) -> Option<Folded> {
    let as_f64 = |bits: u64| f64::from_bits(bits);
    let lit = match (target, controller) {
        (Lit::Int(a), Lit::Int(b)) => Lit::Int(a.checked_add(b)?),
        (Lit::Float(a), Lit::Float(b)) => Lit::Float((as_f64(a) + as_f64(b)).to_bits()),
        (Lit::Float(a), Lit::Int(b)) => Lit::Float((as_f64(a) + b as f64).to_bits()),
        (Lit::Int(a), Lit::Float(b)) => {
            let sum = (a as f64 + as_f64(b)).floor();
            if !sum.is_finite() || sum < i64::MIN as f64 || sum > i64::MAX as f64 {
                return None;
            }
            Lit::Int(sum as i64)
        }
        _ => return None,
    };
    Some(Folded::Lit(lit))
}

/// RFC 9165 §2.2 `.cat` and §2.3 `.det`.
///
/// "The target and controller both MUST be strings. The result of the operation
/// has the same type as the target. The concatenation is performed on the bytes
/// in both strings." `.det` is the same "except that both arguments (target and
/// controller) are independently _dedented_ before the concatenation".
fn fold_cat(schema: &Schema, target: Lit, controller: Lit, dedent_first: bool) -> Option<Folded> {
    let payload = |lit: Lit| -> Option<&[u8]> {
        match lit {
            Lit::Text(s) | Lit::Bytes(s) => schema.bytes(s),
            Lit::Int(_) | Lit::Float(_) => None,
        }
    };
    let t = payload(target)?;
    let c = payload(controller)?;
    let (t, c) = if dedent_first {
        (dedent(t), dedent(c))
    } else {
        (t.to_vec(), c.to_vec())
    };
    let mut out = t;
    out.extend_from_slice(&c);
    match target {
        // The result takes the *target's* type, so a byte string concatenated
        // onto a text string yields text — and is then checked for UTF-8 by the
        // caller, which is where §2.2's "MUST be valid UTF-8" is enforced.
        Lit::Text(_) => Some(Folded::Text(out)),
        Lit::Bytes(_) => Some(Folded::Bytes(out)),
        Lit::Int(_) | Lit::Float(_) => None,
    }
}

/// RFC 9165 §2.3's dedenting.
///
/// "(1) determine the smallest number of leading space characters (0x20) that
/// occur in all the non-blank lines, and (2) remove exactly that number of
/// leading space characters from each line. Note that blank lines (lines with
/// zero characters or lines entirely built from space characters) may have
/// fewer leading space characters, in which case all of them are removed."
///
/// Only 0x20 counts, which is what the text says; a tab is an ordinary
/// character here and stops the count.
fn dedent(input: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = split_keeping_newlines(input);
    let mut min = usize::MAX;
    for line in &lines {
        let body = strip_newline(line);
        // A blank line — empty, or nothing but spaces — takes no part in the
        // minimum.
        if body.iter().all(|&b| b == b' ') {
            continue;
        }
        min = min.min(body.iter().take_while(|&&b| b == b' ').count());
    }
    let strip = if min == usize::MAX { 0 } else { min };
    let mut out = Vec::with_capacity(input.len());
    for line in lines {
        let body = strip_newline(line);
        // `min` on the available count is what implements the note: a blank
        // line with fewer leading spaces loses all of them rather than
        // underflowing.
        let available = body.iter().take_while(|&&b| b == b' ').count();
        out.extend_from_slice(&body[available.min(strip)..]);
        out.extend_from_slice(&line[body.len()..]);
    }
    out
}

/// Split on `\n`, keeping the terminator on the line it ends.
fn split_keeping_newlines(input: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in input.iter().enumerate() {
        if b == b'\n' {
            out.push(&input[start..=i]);
            start = i + 1;
        }
    }
    if start < input.len() {
        out.push(&input[start..]);
    }
    out
}

/// A line without its `\n`, if it has one.
fn strip_newline(line: &[u8]) -> &[u8] {
    match line.last() {
        Some(b'\n') => &line[..line.len() - 1],
        _ => line,
    }
}

// ─── O2: choice flattening and deduplication ──────────────────────────────────

/// Collapse nested type choices, drop duplicate arms, and unwrap singletons.
///
/// RFC 8610 §2.2.1 makes `/` an unordered alternative — "one of the types" —
/// so the arm list is a set and both rewrites preserve it. Arm order is still
/// kept stable, first occurrence winning, because the serialized form is a
/// golden file and a reordering nobody can predict would make every diff
/// unreadable.
fn flatten_choices(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let mut any = false;
    for i in 0..schema.node_count() {
        let id = NodeId(i as u32);
        let Some(Node::Choice { arms }) = schema.node(id) else {
            continue;
        };
        let original: Vec<NodeId> = arms.to_vec();

        // Splice nested choices. Bounded by the arena size rather than by a
        // visited set: a choice that reached itself would be a cycle in the
        // node arena, which lowering does not build, and the bound means a
        // rewritten one cannot hang the compiler.
        let mut flat: Vec<NodeId> = Vec::with_capacity(original.len());
        let mut queue: Vec<NodeId> = original.iter().rev().copied().collect();
        let mut spliced = 0u32;
        let budget = schema.node_count() + original.len();
        let mut steps = 0;
        while let Some(arm) = queue.pop() {
            steps += 1;
            if steps > budget {
                flat.push(arm);
                flat.extend(queue.drain(..).rev());
                break;
            }
            match schema.node(arm) {
                Some(Node::Choice { arms: inner }) if arm != id => {
                    spliced += 1;
                    for &nested in inner.iter().rev() {
                        queue.push(nested);
                    }
                }
                _ => flat.push(arm),
            }
        }

        // Deduplicate, by handle and by node content. Content equality catches
        // the pair that two separate lowerings of the same literal produce;
        // anything deeper is O9's job, and running O9 first is what makes this
        // one sharp.
        let mut kept: Vec<NodeId> = Vec::with_capacity(flat.len());
        let mut deduped = 0u32;
        for arm in flat {
            let duplicate = kept.iter().any(|&seen| {
                seen == arm
                    || (schema.node(seen).is_some() && schema.node(seen) == schema.node(arm))
            });
            if duplicate {
                deduped += 1;
            } else {
                kept.push(arm);
            }
        }

        // A one-armed choice *is* the arm. Replacing the choice node with a
        // clone of the arm rather than redirecting references to it keeps every
        // handle valid, which is what lets this run in place.
        if kept.len() == 1 && kept[0] != id {
            if let Some(arm) = schema.node(kept[0]).cloned() {
                if !matches!(arm, Node::Choice { .. }) {
                    schema.replace_node(id, arm);
                    stats.choices_flattened = stats.choices_flattened.saturating_add(spliced);
                    stats.arms_deduped = stats.arms_deduped.saturating_add(deduped);
                    stats.choices_unwrapped = stats.choices_unwrapped.saturating_add(1);
                    any = true;
                    continue;
                }
            }
        }

        if kept != original {
            schema.replace_node(
                id,
                Node::Choice {
                    arms: kept.into_boxed_slice(),
                },
            );
            stats.choices_flattened = stats.choices_flattened.saturating_add(spliced);
            stats.arms_deduped = stats.arms_deduped.saturating_add(deduped);
            any = true;
        }
    }
    any
}

// ─── O4: dead-branch elimination ──────────────────────────────────────────────

/// Remove branches no data item can take.
fn eliminate_dead(schema: &mut Schema, options: &OptOptions, stats: &mut OptStats) -> bool {
    let mut any = resolve_features(schema, options, stats);
    if any {
        // A resolved feature changes what is satisfiable, and the rest of this
        // pass reads A4.
        ensure_facts(schema);
    }
    any |= prune_choice_arms(schema, stats);
    if any {
        ensure_facts(schema);
    }
    any |= prune_group_entries(schema, stats);
    if any {
        ensure_facts(schema);
    }
    any |= prune_group_choices(schema, stats);
    any
}

/// Resolve `.feature` against the manifest (RFC 9165 §4).
///
/// An enabled feature's control node becomes its target; a disabled one becomes
/// a choice with no arms, which is this IR's canonical empty type — A4 marks it
/// unsatisfiable and `ir::interp` refuses it, so the rest of the optimizer and
/// the interpreter agree without a special case. An unconfigured name is left
/// alone: §4's point is that a feature is a *build* decision, and a schema
/// compiled without a manifest must not have its optional parts silently
/// deleted.
fn resolve_features(schema: &mut Schema, options: &OptOptions, stats: &mut OptStats) -> bool {
    let Some(manifest) = options.features.as_ref() else {
        return false;
    };
    let mut rewrites: Vec<(NodeId, Node)> = Vec::new();
    for i in 0..schema.node_count() {
        let id = NodeId(i as u32);
        let Some(Node::Control {
            op: CtlOp::Feature,
            target,
            controller,
        }) = schema.node(id)
        else {
            continue;
        };
        let Some(Lit::Text(payload)) = literal_at(schema, *controller) else {
            continue;
        };
        let Some(name) = schema.text(payload) else {
            continue;
        };
        match manifest.resolve(name) {
            Some(true) => {
                if let Some(node) = schema.node(*target).cloned() {
                    rewrites.push((id, node));
                }
            }
            Some(false) => rewrites.push((id, Node::Choice { arms: Box::new([]) })),
            None => {}
        }
    }
    if rewrites.is_empty() {
        return false;
    }
    for (id, node) in rewrites {
        if schema.replace_node(id, node) {
            stats.features_resolved = stats.features_resolved.saturating_add(1);
        }
    }
    true
}

/// Drop unsatisfiable arms from type choices.
///
/// A choice all of whose arms are unsatisfiable is left alone rather than
/// emptied: it is already unsatisfiable, so emptying it buys nothing, and
/// leaving the arms in place keeps the provenance a diagnostic needs in order
/// to say *which* arm the author should look at.
fn prune_choice_arms(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let mut rewrites: Vec<(NodeId, Box<[NodeId]>)> = Vec::new();
    for i in 0..schema.node_count() {
        let id = NodeId(i as u32);
        let Some(Node::Choice { arms }) = schema.node(id) else {
            continue;
        };
        let facts = schema.facts();
        let kept: Vec<NodeId> = arms
            .iter()
            .copied()
            .filter(|&a| !facts.is_unsatisfiable(a))
            .collect();
        if kept.len() < arms.len() && !kept.is_empty() {
            rewrites.push((id, kept.into_boxed_slice()));
        }
    }
    if rewrites.is_empty() {
        return false;
    }
    for (id, arms) in rewrites {
        let removed = match schema.node(id) {
            Some(Node::Choice { arms: old }) => (old.len() - arms.len()) as u32,
            _ => 0,
        };
        if schema.replace_node(id, Node::Choice { arms }) {
            stats.arms_removed = stats.arms_removed.saturating_add(removed);
        }
    }
    true
}

/// Drop optional entries whose value type matches nothing.
///
/// Three conditions, all necessary:
///
/// * the occurrence allows zero — otherwise the entry sinks the whole group
///   choice, which [`prune_group_choices`] handles;
/// * the entry carries no cut — see this module's documentation for the
///   `{? a: <unsat> ^, * tstr => any}` counter-example;
/// * the body is a plain value — A4 records emptiness per node, and an entry
///   that splices a group or an included rule would need a group-level answer
///   this pass does not have. Leaving those in place costs an optimization.
fn prune_group_entries(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let mut rewrites: Vec<(ChoiceId, Box<[Entry]>, u32)> = Vec::new();
    for i in 0..schema.choice_count() {
        let id = ChoiceId(i as u32);
        let Some(choice) = schema.choice(id) else {
            continue;
        };
        let facts = schema.facts();
        let kept: Vec<Entry> = choice
            .entries
            .iter()
            .filter(|entry| {
                let dead = entry.occur.allows_zero()
                    && !entry.cut
                    && matches!(entry.key, Key::None | Key::Lit(_) | Key::Type(_))
                    && match &entry.body {
                        EntryBody::Value(node) => facts.is_unsatisfiable(*node),
                        EntryBody::Group(_) | EntryBody::Include { .. } => false,
                    };
                !dead
            })
            .cloned()
            .collect();
        let removed = (choice.entries.len() - kept.len()) as u32;
        if removed > 0 {
            rewrites.push((id, kept.into_boxed_slice(), removed));
        }
    }
    if rewrites.is_empty() {
        return false;
    }
    for (id, entries, removed) in rewrites {
        if schema.replace_choice(id, GroupChoice { entries }) {
            stats.entries_removed = stats.entries_removed.saturating_add(removed);
        }
    }
    true
}

/// Drop group choices that no sequence can match.
///
/// Only when at least one choice survives. A group with every alternative dead
/// is already unsatisfiable, and emptying it would turn it into
/// `Group::nothing()`, which matches the *empty sequence* — the one rewrite in
/// this file that would change a verdict in the wrong direction.
fn prune_group_choices(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let mut rewrites: Vec<(GroupId, Box<[ChoiceId]>, u32)> = Vec::new();
    for i in 0..schema.group_count() {
        let id = GroupId(i as u32);
        let Some(group) = schema.group(id) else {
            continue;
        };
        if group.choices.len() < 2 {
            continue;
        }
        let kept: Vec<ChoiceId> = group
            .choices
            .iter()
            .copied()
            .filter(|&c| !choice_is_dead(schema, c))
            .collect();
        let removed = (group.choices.len() - kept.len()) as u32;
        if removed > 0 && !kept.is_empty() {
            rewrites.push((id, kept.into_boxed_slice(), removed));
        }
    }
    if rewrites.is_empty() {
        return false;
    }
    for (id, choices, removed) in rewrites {
        if schema.replace_group(id, Group { choices }) {
            stats.group_choices_removed = stats.group_choices_removed.saturating_add(removed);
        }
    }
    true
}

/// Whether this alternative requires something A4 proved empty.
fn choice_is_dead(schema: &Schema, id: ChoiceId) -> bool {
    let Some(choice) = schema.choice(id) else {
        return false;
    };
    let facts = schema.facts();
    choice.entries.iter().any(|entry| {
        if !entry.occur.is_satisfiable() {
            return true;
        }
        if entry.occur.allows_zero() {
            return false;
        }
        if let Key::Type(key) = &entry.key {
            if facts.is_unsatisfiable(*key) {
                return true;
            }
        }
        match &entry.body {
            EntryBody::Value(node) => facts.is_unsatisfiable(*node),
            EntryBody::Group(_) | EntryBody::Include { .. } => false,
        }
    })
}

// ─── O8: inlining ─────────────────────────────────────────────────────────────

/// Replace a reference to a small, non-recursive type rule with its body.
///
/// Licensed by RFC 8610 Appendix C, which states name substitution to be
/// semantically transparent: "the rule name is replaced by the type or group it
/// stands for". The guards are what keep it terminating and bounded:
///
/// * **non-recursive**, from A1 — RFC 8610 §3.1's own example is `[* tree]`
///   inside `tree`, and inlining that does not terminate;
/// * **a type rule** — a reference to a *group* rule in a value position is
///   design question S6, resolved towards splicing, and substituting a node for
///   it would decide the question by accident;
/// * **small, or referred to once** — a single reference cannot grow the arena,
///   because the inlined node shares its children with the body it came from.
fn inline_refs(schema: &mut Schema, options: &OptOptions, stats: &mut OptStats) -> bool {
    let mut rewrites: Vec<(NodeId, Node)> = Vec::new();
    for i in 0..schema.node_count() {
        let id = NodeId(i as u32);
        let Some(Node::Ref(rule)) = schema.node(id) else {
            continue;
        };
        let rule = *rule;
        let facts = schema.facts();
        if facts.is_recursive(rule) {
            continue;
        }
        let Some(RuleBody::Type(body)) = schema.rule(rule).map(|r| &r.body).copied_type() else {
            continue;
        };
        if body == id {
            continue;
        }
        let worth_it =
            facts.ref_count(rule) <= 1 || facts.size_of(body).nodes <= options.inline_max_nodes;
        if !worth_it {
            continue;
        }
        // Substituting one `Ref` for another would make no progress and could
        // ping-pong between rounds.
        match schema.node(body) {
            Some(Node::Ref(_)) | None => continue,
            Some(node) => rewrites.push((id, node.clone())),
        }
    }
    if rewrites.is_empty() {
        return false;
    }
    for (id, node) in rewrites {
        if schema.replace_node(id, node) {
            stats.refs_inlined = stats.refs_inlined.saturating_add(1);
        }
    }
    true
}

/// Helper so that the `let Some(RuleBody::Type(_))` pattern above reads as one
/// fallible step rather than two.
trait CopiedType {
    fn copied_type(self) -> Option<RuleBody>;
}

impl CopiedType for Option<&RuleBody> {
    fn copied_type(self) -> Option<RuleBody> {
        match self? {
            RuleBody::Type(node) => Some(RuleBody::Type(*node)),
            RuleBody::Group(group) => Some(RuleBody::Group(*group)),
        }
    }
}

// ─── O9: hash-consing ─────────────────────────────────────────────────────────

/// Point every handle at one representative of each structurally identical
/// value.
///
/// Done by redirecting handles rather than by rebuilding the arenas. A rebuild
/// would be tidier — it would also compact away the duplicates — but it
/// invalidates every handle in the schema, and this pass has to be composable
/// with the others in a single round. The duplicates are left orphaned for a
/// dead-node elimination pass to compact.
///
/// Iterated to a fixpoint because two values are equal only once their children
/// have been canonicalized, and the three arenas reference one another
/// (node → group → choice → node), so no single ordering of one sweep suffices.
/// Each round maps a handle only to a lower-or-equal handle, so the maps are
/// monotone decreasing and the loop terminates.
// The three sweeps below index their own `*_repr` vector by the loop counter.
// `iter_mut().enumerate()` would express two of them and not the third — the
// node sweep reads `node_repr` while writing it — and three sweeps that do the
// same thing should look the same.
#[allow(clippy::needless_range_loop)]
fn hash_cons(schema: &mut Schema, stats: &mut OptStats) -> bool {
    let nodes = schema.node_count();
    let groups = schema.group_count();
    let choices = schema.choice_count();

    let mut node_repr: Vec<u32> = (0..nodes as u32).collect();
    let mut group_repr: Vec<u32> = (0..groups as u32).collect();
    let mut choice_repr: Vec<u32> = (0..choices as u32).collect();

    // At most as many rounds as the longest chain of arenas, plus slack: each
    // round either finds a new merge or stops.
    for _ in 0..(nodes + groups + choices + 4) {
        let mut changed = false;

        let mut seen: HashMap<Node, u32> = HashMap::with_capacity(nodes);
        for i in 0..nodes {
            let Some(node) = schema.node(NodeId(i as u32)) else {
                continue;
            };
            let canonical = canonical_node(node, &node_repr, &group_repr);
            let rep = *seen.entry(canonical).or_insert(i as u32);
            if node_repr[i] != rep {
                node_repr[i] = rep;
                changed = true;
            }
        }

        let mut seen: HashMap<GroupChoice, u32> = HashMap::with_capacity(choices);
        for i in 0..choices {
            let Some(choice) = schema.choice(ChoiceId(i as u32)) else {
                continue;
            };
            let canonical = canonical_choice(choice, &node_repr, &group_repr);
            let rep = *seen.entry(canonical).or_insert(i as u32);
            if choice_repr[i] != rep {
                choice_repr[i] = rep;
                changed = true;
            }
        }

        let mut seen: HashMap<Group, u32> = HashMap::with_capacity(groups);
        for i in 0..groups {
            let Some(group) = schema.group(GroupId(i as u32)) else {
                continue;
            };
            let canonical = Group {
                choices: group
                    .choices
                    .iter()
                    .map(|c| ChoiceId(choice_repr[c.0 as usize]))
                    .collect(),
            };
            let rep = *seen.entry(canonical).or_insert(i as u32);
            if group_repr[i] != rep {
                group_repr[i] = rep;
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    // Apply. Each arena's own contents are rewritten through the maps, and so
    // are the rule bodies, so nothing live still points at a duplicate.
    //
    // `applied` rather than "the maps are not the identity" is what this pass
    // reports as progress. The duplicates stay in the arena — this is a
    // redirect, not a rebuild — so a second call finds the same maps and must
    // not claim to have changed anything, or the driver in [`optimize`] would
    // run until it hit [`OptOptions::max_rounds`] on every schema with two
    // equal subtrees in it.
    let mut applied = 0u32;
    for i in 0..nodes {
        let id = NodeId(i as u32);
        if let Some(node) = schema.node(id) {
            let rewritten = canonical_node(node, &node_repr, &group_repr);
            if &rewritten != node && schema.replace_node(id, rewritten) {
                applied += 1;
            }
        }
    }
    for i in 0..choices {
        let id = ChoiceId(i as u32);
        if let Some(choice) = schema.choice(id) {
            let rewritten = canonical_choice(choice, &node_repr, &group_repr);
            if &rewritten != choice && schema.replace_choice(id, rewritten) {
                applied += 1;
            }
        }
    }
    for i in 0..groups {
        let id = GroupId(i as u32);
        if let Some(group) = schema.group(id) {
            let rewritten = Group {
                choices: group
                    .choices
                    .iter()
                    .map(|c| ChoiceId(choice_repr[c.0 as usize]))
                    .collect(),
            };
            if &rewritten != group && schema.replace_group(id, rewritten) {
                applied += 1;
            }
        }
    }
    let rule_bodies: Vec<(RuleId, RuleBody)> = schema
        .rules()
        .filter_map(|(id, rule)| {
            let body = match rule.body {
                RuleBody::Type(node) => RuleBody::Type(NodeId(node_repr[node.0 as usize])),
                RuleBody::Group(group) => RuleBody::Group(GroupId(group_repr[group.0 as usize])),
            };
            (body != rule.body).then_some((id, body))
        })
        .collect();
    for (id, body) in rule_bodies {
        if schema.set_rule_body(id, body) {
            applied += 1;
        }
    }

    if applied == 0 {
        return false;
    }

    // The counts are of *duplicates found*, not of edits made: one
    // representative with four twins is three shared handles however many
    // places pointed at them.
    let redirected = |repr: &[u32]| {
        repr.iter()
            .enumerate()
            .filter(|&(i, &r)| r != i as u32)
            .count() as u32
    };
    stats.nodes_shared = stats.nodes_shared.saturating_add(redirected(&node_repr));
    stats.groups_shared = stats.groups_shared.saturating_add(redirected(&group_repr));
    stats.choices_shared = stats
        .choices_shared
        .saturating_add(redirected(&choice_repr));
    true
}

/// `node` with every child handle replaced by its representative.
fn canonical_node(node: &Node, node_repr: &[u32], group_repr: &[u32]) -> Node {
    let n = |id: NodeId| NodeId(node_repr[id.0 as usize]);
    let g = |id: GroupId| GroupId(group_repr[id.0 as usize]);
    match node {
        Node::Any | Node::Lit(_) | Node::Param(_) | Node::Unresolved(_) | Node::Ref(_) => {
            node.clone()
        }
        Node::Major { major, ai } => Node::Major {
            major: *major,
            ai: canonical_head(ai, node_repr),
        },
        Node::Range { lo, hi, inclusive } => Node::Range {
            lo: n(*lo),
            hi: n(*hi),
            inclusive: *inclusive,
        },
        Node::Tag { number, inner } => Node::Tag {
            number: canonical_head(number, node_repr),
            inner: n(*inner),
        },
        Node::Choice { arms } => Node::Choice {
            arms: arms.iter().map(|&a| n(a)).collect(),
        },
        Node::Map(group) => Node::Map(g(*group)),
        Node::Array(group) => Node::Array(g(*group)),
        Node::Enum(group) => Node::Enum(g(*group)),
        Node::Control {
            op,
            target,
            controller,
        } => Node::Control {
            op: op.clone(),
            target: n(*target),
            controller: n(*controller),
        },
        Node::Inst { rule, args } => Node::Inst {
            rule: *rule,
            args: args.iter().map(|&a| n(a)).collect(),
        },
        Node::Unwrap { rule, args } => Node::Unwrap {
            rule: *rule,
            args: args.iter().map(|&a| n(a)).collect(),
        },
    }
}

fn canonical_head(sel: &HeadSel, node_repr: &[u32]) -> HeadSel {
    match sel {
        HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(_, _) => sel.clone(),
        HeadSel::Dynamic(node) => HeadSel::Dynamic(NodeId(node_repr[node.0 as usize])),
        HeadSel::Set(items) => {
            HeadSel::Set(items.iter().map(|i| canonical_head(i, node_repr)).collect())
        }
    }
}

/// `choice` with every child handle replaced by its representative.
///
/// [`Entry::prov`] is carried through untouched, which is what makes two
/// choices that differ only in provenance stay distinct. See this module's
/// documentation.
fn canonical_choice(choice: &GroupChoice, node_repr: &[u32], group_repr: &[u32]) -> GroupChoice {
    let n = |id: NodeId| NodeId(node_repr[id.0 as usize]);
    let g = |id: GroupId| GroupId(group_repr[id.0 as usize]);
    GroupChoice {
        entries: choice
            .entries
            .iter()
            .map(|entry| Entry {
                occur: entry.occur,
                key: match &entry.key {
                    Key::None => Key::None,
                    Key::Lit(lit) => Key::Lit(*lit),
                    Key::Type(node) => Key::Type(n(*node)),
                },
                body: match &entry.body {
                    EntryBody::Value(node) => EntryBody::Value(n(*node)),
                    EntryBody::Group(group) => EntryBody::Group(g(*group)),
                    EntryBody::Include { rule, args, unwrap } => EntryBody::Include {
                        rule: *rule,
                        args: args.iter().map(|&a| n(a)).collect(),
                        unwrap: *unwrap,
                    },
                },
                cut: entry.cut,
                prov: entry.prov,
            })
            .collect(),
    }
}

// ─── O10: layout selection ────────────────────────────────────────────────────

/// Plan a decoded field for every group entry.
///
/// Reads A4 and A5 and writes nothing to the schema. The one decision with
/// teeth is `.default`: RFC 8610 §3.8.6 says a defaulted member "can be left
/// out", and that the operator "implies a `.ne` control" on the same value. So
/// the field can be a plain `T` initialized to the default rather than an
/// `Option<T>` — and because the implied `.ne` means the default is the one
/// value the member can never carry when it *is* present, the two readings
/// cannot be confused at run time.
fn plan_layout(schema: &Schema) -> Plans {
    let facts = schema.facts();
    let fields = (0..schema.choice_count())
        .map(|i| {
            let Some(choice) = schema.choice(ChoiceId(i as u32)) else {
                return Box::<[FieldPlan]>::from(Vec::new());
            };
            choice
                .entries
                .iter()
                .map(|entry| {
                    let value = match &entry.body {
                        EntryBody::Value(node) => Some(*node),
                        EntryBody::Group(_) | EntryBody::Include { .. } => None,
                    };
                    let unsatisfiable = value.is_some_and(|node| facts.is_unsatisfiable(node));
                    let borrows = match value {
                        Some(node) => facts.node_borrows(node),
                        // A spliced group's fields are planned under the
                        // choice that holds them, so this plan stands for the
                        // splice itself; `true` keeps a backend that reads it
                        // anyway on the side that compiles.
                        None => true,
                    } || matches!(&entry.key, Key::Type(key) if facts.node_borrows(*key));
                    FieldPlan {
                        presence: presence_of(schema, entry, value, unsatisfiable),
                        borrows,
                        repeat: repeat_of(entry.occur),
                    }
                })
                .collect()
        })
        .collect();
    Plans { fields }
}

fn presence_of(
    schema: &Schema,
    entry: &Entry,
    value: Option<NodeId>,
    unsatisfiable: bool,
) -> Presence {
    if unsatisfiable {
        return Presence::Never;
    }
    // A repeating entry is always "present" — as a collection, possibly an
    // empty one. `Repeat` is what carries the count, and wrapping a `Vec` in an
    // `Option` to say "no elements" would be a second way of spelling the same
    // state.
    if entry.occur.is_repeating() || !entry.occur.allows_zero() {
        return Presence::Always;
    }
    match value.and_then(|node| default_literal(schema, node)) {
        Some(lit) => Presence::Default(lit),
        None => Presence::Optional,
    }
}

/// The literal a `.default` on `node` supplies, if there is one.
fn default_literal(schema: &Schema, node: NodeId) -> Option<LitId> {
    let (_, resolved) = schema.resolve(node)?;
    let Node::Control {
        op: CtlOp::Default,
        controller,
        ..
    } = resolved
    else {
        return None;
    };
    match schema.resolve(*controller)? {
        (_, Node::Lit(lit)) => Some(*lit),
        _ => None,
    }
}

fn repeat_of(occur: Occur) -> Repeat {
    match occur.hi {
        Some(1) => Repeat::Once,
        Some(hi) => Repeat::Bounded(occur.lo, hi),
        None => Repeat::Unbounded(occur.lo),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::node::StrId;

    /// RFC 9165 §2.3's definition, clause by clause.
    #[test]
    fn dedenting_follows_rfc_9165_clause_by_clause() {
        let cases: &[(&str, &str, &str)] = &[
            // "determining the smallest amount of leftmost blank space
            // (number of leading space characters) present in all the
            // non-blank lines, and removing exactly that number".
            (
                "the minimum is removed, not all of it",
                "  a\n    b",
                "a\n  b",
            ),
            (
                "one flush line pins the minimum at zero",
                "a\n    b",
                "a\n    b",
            ),
            // "For blank (blank space only or empty) lines, there may be fewer
            // (or no) leading space characters than this amount, in which case
            // all leading space is removed."
            (
                "a blank line does not lower the minimum",
                "    a\n\n    b",
                "a\n\nb",
            ),
            (
                "a short blank line loses what it has",
                "    a\n  \n    b",
                "a\n\nb",
            ),
            // Clause 2 says "removing exactly that number", and only grants the
            // exemption to blank lines that have *fewer*. A blank line with
            // more keeps the excess rather than being flushed left.
            (
                "a longer blank line keeps its excess",
                "  a\n      \n  b",
                "a\n    \nb",
            ),
            // RFC 9165 Figure 3's literal, verbatim: it opens with a newline,
            // so its first line is blank and takes no part in the minimum.
            (
                "Figure 3's literal",
                "\n  oid = 1*arc\n  roid = *arc\n  arc = [nlsb] %x00-7f\n  nlsb = %x81-ff *%x80-ff\n",
                "\noid = 1*arc\nroid = *arc\narc = [nlsb] %x00-7f\nnlsb = %x81-ff *%x80-ff\n",
            ),
            // Only 0x20 counts. A tab is an ordinary character, so it stops the
            // count rather than being treated as indentation.
            ("a tab is not leading space", "\ta\n  b", "\ta\n  b"),
            ("nothing to remove", "a\nb", "a\nb"),
            ("every line blank leaves every line alone", "\n\n", "\n\n"),
            ("a single line is flushed left", "    a", "a"),
            ("the empty string", "", ""),
        ];
        for &(label, input, expected) in cases {
            let got = dedent(input.as_bytes());
            assert_eq!(
                String::from_utf8_lossy(&got),
                expected,
                "{label}: dedent({input:?})"
            );
        }
    }

    /// RFC 9165 §2.1's conversion rules, including the one that is easy to get
    /// backwards: the sum takes the *target's* type, and a float converted to
    /// an integer "selects its floor".
    #[test]
    fn addition_converts_towards_the_target() {
        let f = |v: f64| Lit::Float(v.to_bits());
        assert_eq!(
            folded_lit(fold_plus(Lit::Int(1), Lit::Int(2))),
            Some(Lit::Int(3))
        );
        assert_eq!(
            folded_lit(fold_plus(Lit::Int(1), f(1.5))),
            Some(Lit::Int(2)),
            "an integer target floors the sum, so 1 .plus 1.5 is 2 and not 2.5"
        );
        assert_eq!(
            folded_lit(fold_plus(Lit::Int(1), f(-1.5))),
            Some(Lit::Int(-1)),
            "flooring is towards negative infinity, not towards zero"
        );
        assert_eq!(folded_lit(fold_plus(f(1.5), Lit::Int(1))), Some(f(2.5)));
        assert_eq!(folded_lit(fold_plus(f(0.5), f(0.25))), Some(f(0.75)));

        // Not numeric: a schema error for `validate` to report, left unfolded.
        assert!(fold_plus(Lit::Int(1), Lit::Text(StrId(0))).is_none());
        assert!(fold_plus(Lit::Text(StrId(0)), Lit::Int(1)).is_none());

        // Out of range in either direction: folding would have to wrap or
        // saturate, and both are silently wrong answers.
        assert!(fold_plus(Lit::Int(i64::MAX), Lit::Int(1)).is_none());
        assert!(fold_plus(Lit::Int(i64::MIN), Lit::Int(-1)).is_none());
        assert!(fold_plus(Lit::Int(0), f(1e300)).is_none());
        assert!(fold_plus(Lit::Int(0), f(f64::NAN)).is_none());
    }

    fn folded_lit(f: Option<Folded>) -> Option<Lit> {
        match f? {
            Folded::Lit(lit) => Some(lit),
            Folded::Text(_) | Folded::Bytes(_) => None,
        }
    }
}
