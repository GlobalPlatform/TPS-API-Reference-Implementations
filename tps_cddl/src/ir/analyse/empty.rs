/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Analysis A4 — emptiness and nullability.
//!
//! Two questions:
//!
//! * **Unsatisfiable** (per node, per group): no data item or sequence matches
//!   this. `int .and tstr` is the obvious case; `a = a` is the one only a
//!   fixpoint finds; `[1 .and tstr]` is the one that needs the group answer.
//! * **Nullable** (per group): this group can match the empty sequence of data
//!   items. `(? a: int)` can, `(a: int)` cannot, and `()` can.
//!
//! The two defaults run in opposite directions, and that is not an accident.
//! Unsatisfiability licenses *deleting* a branch, so it may be claimed only when
//! proved, and the default is `false`. Nullability is read to conclude that a
//! group must consume something, which licenses pruning a branch that can be
//! taken, so the default is `true`. [`Facts`](crate::ir::Facts)'s accessors are
//! where those defaults live; this pass only has to get the proved cases right.
//!
//! # Why both are iterated rather than memoized depth-first
//!
//! A memoizing walk has to answer a back edge with *something*, and whatever it
//! answers contaminates every result computed under it. Consider
//! `a = [b] / 1` with `b = [a]`. A walk that answers a back edge "unsatisfiable"
//! reaches `b` through `a`, finds `a` on the stack, concludes `[a]` is empty,
//! and caches `b` as unsatisfiable — but `b = [[1]]`'s shape plainly has an
//! inhabitant, and a cached `true` there is a licence to delete a live rule.
//!
//! So both are explicit fixpoints, each started at the end its inductive
//! definition demands. Emptiness starts at *true* everywhere and relaxes: that
//! is the same iteration as building up the inhabitant sets from the empty set,
//! which is the least fixpoint CDDL's recursive rules denote, and it is why
//! `a = a` is correctly reported empty while the example above is not.
//! Nullability starts at *false* and grows, because "matches the empty
//! sequence" is derived in finitely many steps or not at all.
//!
//! A node marked unsatisfiable here agrees with `ir::interp`, which returns
//! `false` for it. That agreement is what the Phase 3 gate measures: dead-branch
//! elimination may only remove branches the interpreter already refused.
//!
//! See `CDDL_IR_DESIGN.md` §9 and §10.

use crate::ir::node::{EntryBody, Key, Node, NodeId, RuleBody};
use crate::ir::{ChoiceId, CtlOp, Facts, GroupId, Schema};

/// Compute A4 into `facts`.
///
/// A2 and A3 must already be in `facts`: the emptiness of an intersection of
/// major types is decided there, not rediscovered here.
pub(super) fn compute(schema: &Schema, facts: &mut Facts) {
    let (node_unsat, _group_unsat) = unsatisfiable(schema);
    facts.unsatisfiable = node_unsat;
    // A2 proves emptiness for everything whose major set collapsed, and A3 for
    // everything whose refinement did — a reversed range, for instance, which
    // the structural pass above cannot see because both of its bounds are
    // perfectly good integers. Folding those in here rather than asking three
    // questions at every use site is the point of having one
    // `is_unsatisfiable`.
    for i in 0..facts.unsatisfiable.len() {
        let id = NodeId(i as u32);
        if facts.major_of(id).is_empty() || facts.first_of(id).is_empty() {
            facts.unsatisfiable[i] = true;
        }
    }
    facts.nullable = nullable(schema);
}

// ─── Unsatisfiability ─────────────────────────────────────────────────────────

/// Iterate the emptiness equations to a fixpoint, returning the per-node and
/// per-group answers.
///
/// Both vectors start at `true` and only ever relax to `false`, so the loop
/// terminates in at most as many rounds as there are handles. The cap is a
/// safety net; hitting it fills both vectors with `false`, which costs
/// optimization rather than correctness.
fn unsatisfiable(schema: &Schema) -> (Vec<bool>, Vec<bool>) {
    let nodes = schema.node_count();
    let groups = schema.group_count();
    let mut node_unsat = vec![true; nodes];
    let mut group_unsat = vec![true; groups];
    let cap = nodes + groups + 16;
    for _ in 0..cap {
        let mut changed = false;
        // Descending, for the reason A2 gives: lowering emits a body after the
        // references to it, so information flows from high handles to low.
        for i in (0..groups).rev() {
            let next = group_is_unsat(schema, &node_unsat, &group_unsat, GroupId(i as u32));
            if next != group_unsat[i] {
                group_unsat[i] = next;
                changed = true;
            }
        }
        for i in (0..nodes).rev() {
            let next = node_is_unsat(schema, &node_unsat, &group_unsat, NodeId(i as u32));
            if next != node_unsat[i] {
                node_unsat[i] = next;
                changed = true;
            }
        }
        if !changed {
            return (node_unsat, group_unsat);
        }
    }
    (vec![false; nodes], vec![false; groups])
}

/// One step of the per-node emptiness equation.
fn node_is_unsat(schema: &Schema, nodes: &[bool], groups: &[bool], id: NodeId) -> bool {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(false);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(false);
    let Some(node) = schema.node(id) else {
        return false;
    };
    match node {
        Node::Any | Node::Major { .. } | Node::Lit(_) => false,

        Node::Range { lo, hi, .. } => n(*lo) || n(*hi),

        Node::Tag { inner, .. } => n(*inner),

        // A choice is empty when every arm is — and a choice with no arms is
        // empty, which `all` on an empty slice gets right.
        Node::Choice { arms } => arms.iter().all(|&a| n(a)),

        Node::Map(group) | Node::Array(group) => g(*group),

        // `&group` (RFC 8610 §2.2.2.2) is the choice of the values its entries
        // can take, so it is empty when every one of them is.
        Node::Enum(group) => enum_is_unsat(schema, nodes, *group),

        Node::Control {
            op,
            target,
            controller,
        } => match op {
            // §3.8.5: the item must match both sides, so either side being
            // empty empties the whole.
            CtlOp::Within | CtlOp::And => n(*target) || n(*controller),
            // Every other operator narrows its target, so an empty target is
            // the only thing provable without evaluating the operator — and
            // evaluating it is O1's job, after which this analysis runs again
            // over the folded node.
            _ => n(*target),
        },

        Node::Ref(rule) => match schema.rule(*rule).map(|r| &r.body) {
            Some(RuleBody::Type(body)) => n(*body),
            // The S6 reading: a group rule in a value position is a splice, not
            // an empty type. Claiming emptiness here is what would delete
            // `{$$socket}`, `[g]` with `g = (int, int)`, and `{g}` with
            // `g = (x: int)` — the shapes `interp::group_in_value_position`
            // exists to handle.
            Some(RuleBody::Group(_)) => false,
            None => false,
        },

        // Scaffolding and unresolved names match nothing — the same verdict
        // `ir::interp` reaches, where it carries a `Caveat::Scaffolding`.
        Node::Unwrap { .. } | Node::Inst { .. } | Node::Param(_) | Node::Unresolved(_) => true,
    }
}

/// One step of the per-group emptiness equation.
fn group_is_unsat(schema: &Schema, nodes: &[bool], groups: &[bool], id: GroupId) -> bool {
    let Some(group) = schema.group(id) else {
        return false;
    };
    // `Group::nothing()` has no choices and matches the empty sequence, which
    // is a match; `all` on an empty slice would say otherwise.
    if group.choices.is_empty() {
        return false;
    }
    // RFC 8610 §3.2 gives `//` the semantics of alternatives, so one
    // satisfiable alternative is enough.
    group
        .choices
        .iter()
        .all(|&c| choice_is_unsat(schema, nodes, groups, c))
}

/// Whether no sequence matches this one alternative.
///
/// An alternative fails only if it *requires* something unsatisfiable. An
/// optional entry whose type is empty does not sink the alternative — the
/// alternative just always takes the zero-occurrence branch, which is exactly
/// the rewrite O4 performs.
fn choice_is_unsat(schema: &Schema, nodes: &[bool], groups: &[bool], id: ChoiceId) -> bool {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(false);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(false);
    let Some(choice) = schema.choice(id) else {
        return false;
    };
    for entry in choice.entries.iter() {
        // `3*1` and friends: an occurrence indicator with no admissible count.
        if !entry.occur.is_satisfiable() {
            return true;
        }
        if entry.occur.allows_zero() {
            continue;
        }
        // A member key that matches nothing makes the entry unmatchable just as
        // surely as a value that does.
        if let Key::Type(key) = &entry.key {
            if n(*key) {
                return true;
            }
        }
        let required_empty = match &entry.body {
            EntryBody::Value(node) => n(*node),
            EntryBody::Group(sub) => g(*sub),
            EntryBody::Include { rule, .. } => match schema.rule(*rule).map(|r| &r.body) {
                Some(RuleBody::Type(body)) => n(*body),
                Some(RuleBody::Group(sub)) => g(*sub),
                // RFC 8610 §3.9 on a socket with no definition: "there is no
                // way to match the socket".
                None => true,
            },
        };
        if required_empty {
            return true;
        }
    }
    false
}

/// Whether every value position reachable in `group` without crossing a
/// reference is unsatisfiable.
///
/// A group with no value positions at all is *not* reported empty: `&()` has no
/// members to choose between, and whether that is an error or an empty type is
/// not something this pass should decide by arithmetic. An included rule is
/// treated as contributing a satisfiable value, because enumerating it needs the
/// splice that only `&`'s own matcher performs.
fn enum_is_unsat(schema: &Schema, nodes: &[bool], group: GroupId) -> bool {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(false);
    let mut any_position = false;
    let mut any_satisfiable = false;
    let mut seen = vec![false; schema.group_count()];
    let mut stack = vec![group];
    while let Some(g) = stack.pop() {
        match seen.get_mut(g.0 as usize) {
            Some(slot) if !*slot => *slot = true,
            _ => continue,
        }
        for entry in schema.group_entries(g) {
            match &entry.body {
                EntryBody::Value(node) => {
                    any_position = true;
                    if !n(*node) {
                        any_satisfiable = true;
                    }
                }
                EntryBody::Group(sub) => stack.push(*sub),
                EntryBody::Include { .. } => {
                    any_position = true;
                    any_satisfiable = true;
                }
            }
        }
    }
    any_position && !any_satisfiable
}

// ─── Nullability ──────────────────────────────────────────────────────────────

/// Iterate the nullability equations to a fixpoint.
///
/// Starts at `false` and grows, because matching the empty sequence is derived
/// in finitely many steps or not at all: `g = (int, g)` consumes unboundedly,
/// and no finite derivation ends in the empty sequence. Hitting the round cap
/// fills the vector with `true`, which is the conservative answer.
fn nullable(schema: &Schema) -> Vec<bool> {
    let groups = schema.group_count();
    let mut out = vec![false; groups];
    let cap = groups + 16;
    for _ in 0..cap {
        let mut changed = false;
        for i in (0..groups).rev() {
            let next = group_is_nullable(schema, &out, GroupId(i as u32));
            if next != out[i] {
                out[i] = next;
                changed = true;
            }
        }
        if !changed {
            return out;
        }
    }
    vec![true; groups]
}

fn group_is_nullable(schema: &Schema, nullable: &[bool], id: GroupId) -> bool {
    let Some(group) = schema.group(id) else {
        return true;
    };
    // `()` matches the empty sequence.
    if group.choices.is_empty() {
        return true;
    }
    // One nullable alternative is enough, because the alternatives are a
    // choice.
    group
        .choices
        .iter()
        .any(|&c| choice_is_nullable(schema, nullable, c))
}

fn choice_is_nullable(schema: &Schema, nullable: &[bool], id: ChoiceId) -> bool {
    let g = |x: GroupId| nullable.get(x.0 as usize).copied().unwrap_or(true);
    let Some(choice) = schema.choice(id) else {
        return true;
    };
    choice.entries.iter().all(|entry| {
        if entry.occur.allows_zero() {
            return true;
        }
        match &entry.body {
            // A value entry consumes one data item, or two with a member key.
            EntryBody::Value(_) => false,
            EntryBody::Group(sub) => g(*sub),
            EntryBody::Include { rule, unwrap, .. } => {
                match schema.rule(*rule).map(|r| &r.body) {
                    Some(RuleBody::Group(sub)) => g(*sub),
                    // `~rule` on an array or map rule splices that container's
                    // own group (RFC 8610 §3.7), so its nullability is the
                    // spliced group's.
                    Some(RuleBody::Type(body)) if *unwrap => match schema.node(*body) {
                        Some(Node::Map(sub)) | Some(Node::Array(sub)) => g(*sub),
                        _ => false,
                    },
                    Some(RuleBody::Type(_)) => false,
                    // An include that resolves to nothing contributes no items,
                    // so the alternative can still match the empty sequence.
                    None => true,
                }
            }
        }
    })
}
