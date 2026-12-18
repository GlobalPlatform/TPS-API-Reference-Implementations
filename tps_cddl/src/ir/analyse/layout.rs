/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Analyses A5 and A6 — how a rule's decoded form is shaped, and what its
//! subtree costs.
//!
//! A5 is the replacement for `gen_common::rule_needs_lifetime`, and the reason
//! it is a replacement rather than a refactor is a single line of that
//! function:
//!
//! ```text
//! if visited.contains(name) { return false; }
//! ```
//!
//! Answering "does this rule borrow?" with `false` on a cycle is unsound in the
//! direction that breaks the build. `node = [tstr, * node]` borrows; the walk
//! reaches `node` again, says `false`, and the generator emits a struct holding
//! a `&str` with no lifetime parameter — code that does not compile. Here the
//! same question is a least fixpoint over the whole schema, which answers every
//! rule in a cycle consistently and correctly: if any member of the cycle
//! reaches a string, every member that can reach that member borrows.
//!
//! What counts as borrowing is deliberately the same set the old walk used —
//! text strings, byte strings, and `any` — so that A5 is a drop-in answer to
//! the same question rather than a differently-calibrated one. Changing the
//! calibration and fixing the cycle bug in one step would make a generator
//! diff impossible to read.
//!
//! A6 estimates the *code* a node's subtree costs to emit, which is what
//! inlining (O8) trades against. It deliberately does not follow references:
//! the cost of a reference is the cost of a call, and adding the callee's cost
//! to every call site is how an inliner talks itself into exponential output.
//!
//! See `CDDL_IR_DESIGN.md` §9 and §11.

use crate::ir::facts::{Layout, Repr, SizeHint};
use crate::ir::node::{EntryBody, HeadSel, Lit, Node, NodeId, RuleBody, RuleId};
use crate::ir::{Facts, GroupId, Schema};

/// How deep `repr_of` will follow a chain of references, tags, and control
/// operators before giving up.
///
/// A bound rather than a visited set because the answer on giving up is
/// [`Repr::Opaque`], which every consumer must already handle, and because the
/// chains this walks are the ones a human wrote: `a = b`, `b = c`, `c = tstr`.
const REPR_DEPTH: u32 = 64;

/// Compute A5 and A6 into `facts`.
pub(super) fn compute(schema: &Schema, facts: &mut Facts) {
    let node_borrows = borrows(schema);
    facts.layout = (0..schema.rule_count())
        .map(|i| {
            let id = RuleId(i as u32);
            Layout {
                borrows: rule_borrows(schema, &node_borrows, id),
                repr: repr_of_rule(schema, id),
            }
        })
        .collect();
    facts.borrows = node_borrows;
    facts.size = sizes(schema);
}

// ─── A5: borrowing ────────────────────────────────────────────────────────────

/// For each node, whether its decoded form holds a reference into the input.
///
/// A least fixpoint from `false`, grown upwards. Unlike A4's emptiness this one
/// is monotone in the growing direction, so a cycle converges to the exact
/// answer rather than to a conservative one — which is the whole improvement
/// over the recursive walk this replaces. The round cap fills every node with
/// `true` if it is ever hit, because a spurious lifetime parameter compiles and
/// a missing one does not.
fn borrows(schema: &Schema) -> Vec<bool> {
    let nodes = schema.node_count();
    let groups = schema.group_count();
    let mut node_borrows = vec![false; nodes];
    let mut group_borrows = vec![false; groups];
    let cap = nodes + groups + 16;
    for _ in 0..cap {
        let mut changed = false;
        for i in (0..groups).rev() {
            let next = group_borrows_step(schema, &node_borrows, &group_borrows, GroupId(i as u32));
            if next != group_borrows[i] {
                group_borrows[i] = next;
                changed = true;
            }
        }
        for i in (0..nodes).rev() {
            let next = node_borrows_step(schema, &node_borrows, &group_borrows, NodeId(i as u32));
            if next != node_borrows[i] {
                node_borrows[i] = next;
                changed = true;
            }
        }
        if !changed {
            return node_borrows;
        }
    }
    vec![true; nodes]
}

fn node_borrows_step(schema: &Schema, nodes: &[bool], groups: &[bool], id: NodeId) -> bool {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(true);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(true);
    let Some(node) = schema.node(id) else {
        return true;
    };
    match node {
        // `any` is decoded as a borrowed view of the item, which is what the
        // existing generator does with `Type2::Any`.
        Node::Any => true,
        // Major types 2 and 3 carry a payload; everything else fits in a
        // register. `#2` and `#3` with a head constraint still carry one.
        Node::Major { major, .. } => matches!(major, 2 | 3),
        Node::Lit(lit) => matches!(schema.lit(*lit), Some(Lit::Text(_)) | Some(Lit::Bytes(_))),
        // A range's inhabitants are numbers (RFC 8610 §2.2.2.1 admits no other
        // kind), so nothing is borrowed however the bounds are written.
        Node::Range { .. } => false,
        Node::Tag { inner, .. } => n(*inner),
        Node::Choice { arms } => arms.iter().any(|&a| n(a)),
        Node::Map(group) | Node::Array(group) | Node::Enum(group) => g(*group),
        // The decoded form of a controlled type is the target's; the controller
        // constrains it and is never itself decoded. `.cbor` is the exception
        // in spirit — its target is a byte string that is then reparsed — and
        // the byte string is already borrowing, so the answer is the same.
        Node::Control { target, .. } => n(*target),
        Node::Ref(rule) => match schema.rule(*rule).map(|r| &r.body) {
            Some(RuleBody::Type(body)) => n(*body),
            Some(RuleBody::Group(group)) => g(*group),
            None => true,
        },
        // Scaffolding has no decoded form. `true` rather than `false` because a
        // backend that meets one must emit something, and a lifetime it does
        // not use is a warning while one it needs and lacks is an error.
        Node::Unwrap { .. } | Node::Inst { .. } | Node::Param(_) | Node::Unresolved(_) => true,
    }
}

fn group_borrows_step(schema: &Schema, nodes: &[bool], groups: &[bool], id: GroupId) -> bool {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(true);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(true);
    let Some(group) = schema.group(id) else {
        return true;
    };
    for &cid in group.choices.iter() {
        let Some(choice) = schema.choice(cid) else {
            return true;
        };
        for entry in choice.entries.iter() {
            // A type-keyed member is decoded with its key — `{tstr => int}`
            // has to hold the key — so a borrowing key makes the group borrow.
            // A *literal* key does not: it is matched, and the field name is
            // what carries it.
            if let crate::ir::Key::Type(key) = &entry.key {
                if n(*key) {
                    return true;
                }
            }
            let borrows = match &entry.body {
                EntryBody::Value(node) => n(*node),
                EntryBody::Group(sub) => g(*sub),
                EntryBody::Include { rule, .. } => match schema.rule(*rule).map(|r| &r.body) {
                    Some(RuleBody::Type(body)) => n(*body),
                    Some(RuleBody::Group(sub)) => g(*sub),
                    None => true,
                },
            };
            if borrows {
                return true;
            }
        }
    }
    false
}

/// Whether `rule`'s own decoded form borrows.
fn rule_borrows(schema: &Schema, node_borrows: &[bool], rule: RuleId) -> bool {
    match schema.rule(rule).map(|r| &r.body) {
        Some(RuleBody::Type(body)) => node_borrows.get(body.0 as usize).copied().unwrap_or(true),
        // A group rule's layout is the layout of the entries it splices, and
        // the per-node fixpoint above already settled each of them; re-deriving
        // it from the group vector would mean keeping that vector alive for no
        // other reader.
        Some(RuleBody::Group(group)) => schema.group_entries(*group).any(|entry| {
            let at = |x: NodeId| node_borrows.get(x.0 as usize).copied().unwrap_or(true);
            match &entry.body {
                EntryBody::Value(node) => at(*node),
                // A nested group or include inside a group rule is reached
                // through the same entries the node fixpoint walked, so the
                // conservative answer here only costs a lifetime parameter.
                EntryBody::Group(_) | EntryBody::Include { .. } => true,
            }
        }),
        None => true,
    }
}

// ─── A5: representation ───────────────────────────────────────────────────────

/// Classify `rule`'s decoded shape.
fn repr_of_rule(schema: &Schema, rule: RuleId) -> Repr {
    match schema.rule(rule).map(|r| &r.body) {
        Some(RuleBody::Type(body)) => repr_of_node(schema, *body, REPR_DEPTH),
        Some(RuleBody::Group(group)) => repr_of_group(schema, *group, REPR_DEPTH),
        None => Repr::Opaque,
    }
}

fn repr_of_node(schema: &Schema, id: NodeId, depth: u32) -> Repr {
    if depth == 0 {
        return Repr::Opaque;
    }
    let Some(node) = schema.node(id) else {
        return Repr::Opaque;
    };
    match node {
        // A literal has one inhabitant, so the decoded form carries no
        // information and the field can be elided entirely.
        Node::Lit(_) => Repr::Unit,
        Node::Major { major, ai } => match (major, ai) {
            (2, _) => Repr::Bytes,
            (3, _) => Repr::Text,
            (0 | 1 | 7, HeadSel::Absent) => Repr::Scalar,
            // `#7.20` is `false` alone: one inhabitant.
            (7, HeadSel::Exact(_)) => Repr::Unit,
            // `#6(...)` is the tagged type's shape; `#` and a head-constrained
            // integer are encodings this analysis does not translate.
            _ => Repr::Opaque,
        },
        Node::Range { .. } => Repr::Scalar,
        // The tag is matched and discarded, so the decoded form is the tagged
        // type's. A backend that wants to round-trip the tag number reads the
        // node, not the layout.
        Node::Tag { inner, .. } => repr_of_node(schema, *inner, depth - 1),
        Node::Array(group) => {
            if is_homogeneous_sequence(schema, *group) {
                Repr::Seq
            } else {
                repr_of_group(schema, *group, depth - 1)
            }
        }
        Node::Map(group) => repr_of_group(schema, *group, depth - 1),
        Node::Enum(_) => Repr::Enum,
        Node::Choice { arms } => match arms.len() {
            0 => Repr::Unit,
            // A one-armed choice is the arm. Lowering leaves these behind
            // whenever a type had a `/` the author later removed, and O2 is
            // what collapses them; reporting the arm's shape means A5 does not
            // have to run after O2 to be useful.
            1 => repr_of_node(schema, arms[0], depth - 1),
            _ => Repr::Enum,
        },
        // A control operator narrows its target without reshaping it.
        Node::Control { target, .. } => repr_of_node(schema, *target, depth - 1),
        Node::Ref(rule) => match schema.rule(*rule).map(|r| &r.body) {
            Some(RuleBody::Type(body)) => repr_of_node(schema, *body, depth - 1),
            Some(RuleBody::Group(group)) => repr_of_group(schema, *group, depth - 1),
            None => Repr::Opaque,
        },
        Node::Any
        | Node::Unwrap { .. }
        | Node::Inst { .. }
        | Node::Param(_)
        | Node::Unresolved(_) => Repr::Opaque,
    }
}

fn repr_of_group(schema: &Schema, id: GroupId, depth: u32) -> Repr {
    if depth == 0 {
        return Repr::Opaque;
    }
    let Some(group) = schema.group(id) else {
        return Repr::Opaque;
    };
    match group.choices.len() {
        // `Group::nothing()` — RFC 8610's empty group.
        0 => Repr::Unit,
        1 => match schema.choice(group.choices[0]) {
            Some(choice) if choice.entries.is_empty() => Repr::Unit,
            Some(_) => Repr::Struct,
            None => Repr::Opaque,
        },
        // Group choices are alternatives, so the decoded form has to say which
        // one was taken.
        _ => Repr::Enum,
    }
}

/// Whether `group` is one repeating entry and nothing else.
///
/// `[* int]` and `[+ tstr]` decode to a collection of one element type;
/// `[int, tstr]` does not, however much it looks like an array. The test is
/// deliberately narrow — one choice, one entry, no member key, a repeating
/// occurrence — because every shape it rejects still gets a correct answer
/// from [`repr_of_group`].
fn is_homogeneous_sequence(schema: &Schema, group: GroupId) -> bool {
    let Some(g) = schema.group(group) else {
        return false;
    };
    let [only] = g.choices.as_ref() else {
        return false;
    };
    let Some(choice) = schema.choice(*only) else {
        return false;
    };
    let [entry] = choice.entries.as_ref() else {
        return false;
    };
    matches!(entry.key, crate::ir::Key::None) && entry.occur.is_repeating()
}

// ─── A6: subtree cost ─────────────────────────────────────────────────────────

/// Estimate every node's subtree cost.
///
/// A single ascending sweep suffices and no memoization table is needed,
/// because lowering emits children before parents and this walk does not follow
/// references: every handle a node mentions other than through a `Ref`,
/// `Inst`, `Unwrap`, or `Include` is strictly smaller than its own. A forward
/// reference would therefore have to come from a rewrite, and the one reading
/// still terminates — it just reports [`SizeHint::LEAF`] for the part it has
/// not reached yet, which under-estimates. Nothing in Phase 3 reads a size for
/// a node it has just rewritten; O8 reads sizes computed by a fresh analysis.
fn sizes(schema: &Schema) -> Vec<SizeHint> {
    let nodes = schema.node_count();
    let mut node_size = vec![SizeHint::LEAF; nodes];
    let mut group_size = vec![SizeHint::LEAF; schema.group_count()];

    // Groups first, in ascending order, for the same reason.
    for i in 0..schema.group_count() {
        group_size[i] = group_size_of(schema, &node_size, &group_size, GroupId(i as u32));
    }
    for i in 0..nodes {
        node_size[i] = node_size_of(schema, &node_size, &group_size, NodeId(i as u32));
    }
    // One more group sweep, so a group holding a node with a larger handle than
    // its own — which only a rewrite produces — is not left at `LEAF`.
    for i in 0..schema.group_count() {
        group_size[i] = group_size_of(schema, &node_size, &group_size, GroupId(i as u32));
    }
    for i in 0..nodes {
        node_size[i] = node_size_of(schema, &node_size, &group_size, NodeId(i as u32));
    }
    node_size
}

fn node_size_of(schema: &Schema, nodes: &[SizeHint], groups: &[SizeHint], id: NodeId) -> SizeHint {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(SizeHint::LEAF);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(SizeHint::LEAF);
    let Some(node) = schema.node(id) else {
        return SizeHint::LEAF;
    };
    match node {
        Node::Any | Node::Lit(_) | Node::Param(_) | Node::Unresolved(_) => SizeHint::LEAF,
        // A reference costs a call, not a copy of the callee. See the module
        // documentation.
        Node::Ref(_) | Node::Inst { .. } | Node::Unwrap { .. } => SizeHint::LEAF,
        Node::Major { ai, .. } => SizeHint::over([head_size(nodes, ai)]),
        Node::Range { lo, hi, .. } => SizeHint::over([n(*lo), n(*hi)]),
        Node::Tag { number, inner } => SizeHint::over([head_size(nodes, number), n(*inner)]),
        Node::Choice { arms } => SizeHint::over(arms.iter().map(|&a| n(a))),
        Node::Map(group) | Node::Array(group) | Node::Enum(group) => SizeHint::over([g(*group)]),
        Node::Control {
            target, controller, ..
        } => SizeHint::over([n(*target), n(*controller)]),
    }
}

fn head_size(nodes: &[SizeHint], sel: &HeadSel) -> SizeHint {
    match sel {
        HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(_, _) => SizeHint::LEAF,
        HeadSel::Dynamic(node) => nodes
            .get(node.0 as usize)
            .copied()
            .unwrap_or(SizeHint::LEAF),
        HeadSel::Set(items) => SizeHint::over(items.iter().map(|i| head_size(nodes, i))),
    }
}

fn group_size_of(
    schema: &Schema,
    nodes: &[SizeHint],
    groups: &[SizeHint],
    id: GroupId,
) -> SizeHint {
    let n = |x: NodeId| nodes.get(x.0 as usize).copied().unwrap_or(SizeHint::LEAF);
    let g = |x: GroupId| groups.get(x.0 as usize).copied().unwrap_or(SizeHint::LEAF);
    let Some(group) = schema.group(id) else {
        return SizeHint::LEAF;
    };
    let mut children = Vec::new();
    for &cid in group.choices.iter() {
        let Some(choice) = schema.choice(cid) else {
            continue;
        };
        for entry in choice.entries.iter() {
            if let crate::ir::Key::Type(key) = &entry.key {
                children.push(n(*key));
            }
            children.push(match &entry.body {
                EntryBody::Value(node) => n(*node),
                EntryBody::Group(sub) => g(*sub),
                EntryBody::Include { .. } => SizeHint::LEAF,
            });
        }
    }
    SizeHint::over(children)
}
