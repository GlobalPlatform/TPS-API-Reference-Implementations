/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Analyses A2 and A3 — what a node's first byte can be.
//!
//! A2 answers it as a set of CBOR major types; A3 refines that with whatever
//! else the schema fixes — integer ranges, exact string payloads, tag numbers,
//! the additional-information values of major type 7. Together they are what
//! replaces `cbor_check::type2_major_key`, which returns a `&str` tag and can
//! therefore only ever be compared for equality.
//!
//! Both are **least** fixpoints, computed from the empty set upwards. That is
//! not merely convenient, it is the right answer: a recursive rule's inhabitants
//! are the least solution of its equations, so `a = a` admits nothing and
//! `tree = [1, * tree]` admits an array. Starting from the full set and
//! shrinking would call the first one satisfiable, and a consumer that trusted
//! it would emit a decoder for a type with no values.
//!
//! One rule has to be stated explicitly, because getting it wrong silently
//! deletes code: **a reference to a group rule has no major set.** Whether
//! `{g}` reads `g` as a group to splice or as a value to match is design
//! question S6, and `ir::interp` resolves it towards splicing. If this analysis
//! called such a reference empty, dead-branch elimination would delete the
//! splice. It is therefore reported as unconstrained.
//!
//! See `CDDL_IR_DESIGN.md` §9 and §7.4.

use crate::ir::facts::{FirstSet, MajorSet};
use crate::ir::node::{EntryBody, HeadSel, Lit, Node, NodeId, RuleBody};
use crate::ir::{CmpOp, CtlOp, Facts, GroupId, Schema};

/// The full value range of CBOR major type 0.
const UINT_MAX: i128 = u64::MAX as i128;
/// The most negative value CBOR major type 1 encodes.
const NINT_MIN: i128 = -1 - UINT_MAX;

/// Additional-information values of major type 7 that carry a float.
const FLOAT_AIS: [u8; 3] = [25, 26, 27];

/// Compute A2 and A3 into `facts`.
pub(super) fn compute(schema: &Schema, facts: &mut Facts) {
    facts.major = majors(schema);
    facts.first = firsts(schema, facts);
}

// ─── A2: major-type sets ──────────────────────────────────────────────────────

/// Iterate the major-set equations to a fixpoint.
///
/// Nodes are visited in descending handle order because lowering emits a
/// rule's body after the references to it, so information flows from high
/// handles to low ones and one descending sweep usually suffices. The round cap
/// is a safety net rather than a bound anyone should reach; if it is ever hit
/// the analysis reports the top element for every node, which costs
/// optimization and not correctness.
fn majors(schema: &Schema) -> Vec<MajorSet> {
    let n = schema.node_count();
    let mut major = vec![MajorSet::EMPTY; n];
    let cap = n + 16;
    for _ in 0..cap {
        let mut changed = false;
        for i in (0..n).rev() {
            let next = major_of(schema, &major, NodeId(i as u32));
            if next != major[i] {
                major[i] = next;
                changed = true;
            }
        }
        if !changed {
            return major;
        }
    }
    vec![MajorSet::ALL; n]
}

/// One step of the A2 equation for `id`.
fn major_of(schema: &Schema, major: &[MajorSet], id: NodeId) -> MajorSet {
    let at = |n: NodeId| major.get(n.0 as usize).copied().unwrap_or(MajorSet::EMPTY);
    let Some(node) = schema.node(id) else {
        return MajorSet::EMPTY;
    };
    // An `#M.ai` whose selector admits nothing matches nothing, whatever the
    // major arm below says. Checked up front so that the arm stays a
    // statement about major types alone.
    if let Node::Major { ai, .. } = node {
        if is_empty_head(ai) {
            return MajorSet::EMPTY;
        }
    }
    match node {
        Node::Any => MajorSet::ALL,
        Node::Major { major: m, .. } => MajorSet::of(*m),
        Node::Lit(lit) => match schema.lit(*lit) {
            Some(Lit::Int(v)) if v < 0 => MajorSet::of(1),
            Some(Lit::Int(_)) => MajorSet::of(0),
            Some(Lit::Float(_)) => MajorSet::SIMPLE,
            Some(Lit::Text(_)) => MajorSet::of(3),
            Some(Lit::Bytes(_)) => MajorSet::of(2),
            None => MajorSet::EMPTY,
        },
        // A range's majors are its bounds' majors: `0..10` is major 0 alone,
        // `-5..5` spans both integer majors, and RFC 8610 §2.2.2.1 permits no
        // mixed-kind range, so a float bound makes both bounds floats.
        Node::Range { lo, hi, .. } => at(*lo).union(at(*hi)),
        Node::Tag { .. } => MajorSet::of(6),
        Node::Choice { arms } => arms
            .iter()
            .fold(MajorSet::EMPTY, |acc, &a| acc.union(at(a))),
        Node::Map(_) => MajorSet::of(5),
        Node::Array(_) => MajorSet::of(4),
        // `&group` is the choice of the values the group's entries can take
        // (RFC 8610 §2.2.2.2), so its majors are those entries' majors.
        Node::Enum(group) => {
            let mut acc = MajorSet::EMPTY;
            for node in group_value_nodes(schema, *group) {
                acc = acc.union(at(node));
            }
            acc
        }
        Node::Control {
            op,
            target,
            controller,
        } => match op {
            // RFC 8610 §3.8.5: the item must match both sides, so the majors
            // are the intersection — which is also how `ir::interp` matches
            // them, and the reason `int .and tstr` is detectably empty.
            CtlOp::Within | CtlOp::And => at(*target).intersect(at(*controller)),
            // Every other operator narrows its target without changing which
            // major types can reach it. For the operators nothing enforces
            // yet (`.regexp`, `.abnf`, `.feature`, an unregistered name) that
            // is exactly right, and for the computed literals it stays right
            // after O1 folds them, because folding replaces the node.
            _ => at(*target),
        },
        Node::Ref(rule) => match schema.rule(*rule).map(|r| &r.body) {
            Some(RuleBody::Type(body)) => at(*body),
            // See the module documentation: a group rule in a value position
            // is design question S6, and claiming it empty would license
            // deleting a splice.
            Some(RuleBody::Group(_)) => MajorSet::ALL,
            None => MajorSet::EMPTY,
        },
        // Lowering scaffolding and unresolved names match nothing, which is
        // also the verdict `ir::interp` reaches on them.
        Node::Unwrap { .. } | Node::Inst { .. } | Node::Param(_) | Node::Unresolved(_) => {
            MajorSet::EMPTY
        }
    }
}

/// Whether a head-number selector admits no number at all.
///
/// Only a `Set` with no members and a reversed `Range` can be empty; an
/// absent selector admits everything and a dynamic one cannot be decided here.
fn is_empty_head(sel: &HeadSel) -> bool {
    match sel {
        HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Dynamic(_) => false,
        HeadSel::Range(lo, hi) => lo > hi,
        HeadSel::Set(items) => items.iter().all(is_empty_head),
    }
}

/// Every node that appears in a value position of `group`, following nested
/// groups but not references.
fn group_value_nodes(schema: &Schema, group: GroupId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut seen = vec![false; schema.group_count()];
    let mut stack = vec![group];
    while let Some(g) = stack.pop() {
        match seen.get_mut(g.0 as usize) {
            Some(slot) if !*slot => *slot = true,
            _ => continue,
        }
        for entry in schema.group_entries(g) {
            match &entry.body {
                EntryBody::Value(node) => out.push(*node),
                EntryBody::Group(sub) => stack.push(*sub),
                EntryBody::Include { .. } => {}
            }
        }
    }
    out
}

// ─── A3: first sets ───────────────────────────────────────────────────────────

/// Compute a first set for every node.
///
/// Memoized depth-first rather than iterated to a fixpoint, because this
/// lattice has no finite height: joining integer ranges can grow a set
/// forever, so a cycle has to be *cut* rather than iterated. The cut coarsens
/// the node to its A2 major set, which is the correct weakening — A2 is the
/// projection of A3, computed in a lattice that does have finite height.
fn firsts(schema: &Schema, facts: &Facts) -> Vec<FirstSet> {
    let n = schema.node_count();
    let mut out = vec![None; n];
    let mut visiting = vec![false; n];
    for i in 0..n {
        first_of(schema, facts, &mut out, &mut visiting, NodeId(i as u32));
    }
    out.into_iter()
        .enumerate()
        .map(|(i, f)| f.unwrap_or_else(|| FirstSet::Majors(facts.major_of(NodeId(i as u32)))))
        .collect()
}

fn first_of(
    schema: &Schema,
    facts: &Facts,
    out: &mut Vec<Option<FirstSet>>,
    visiting: &mut Vec<bool>,
    id: NodeId,
) -> FirstSet {
    let i = id.0 as usize;
    if let Some(Some(done)) = out.get(i) {
        return done.clone();
    }
    // A back edge: the node is its own ancestor, so coarsen to A2's answer.
    if visiting.get(i).copied().unwrap_or(true) {
        return FirstSet::Majors(facts.major_of(id));
    }
    visiting[i] = true;
    let computed = compute_first(schema, facts, out, visiting, id);
    visiting[i] = false;
    out[i] = Some(computed.clone());
    computed
}

fn compute_first(
    schema: &Schema,
    facts: &Facts,
    out: &mut Vec<Option<FirstSet>>,
    visiting: &mut Vec<bool>,
    id: NodeId,
) -> FirstSet {
    let Some(node) = schema.node(id) else {
        return FirstSet::nothing();
    };
    match node {
        Node::Any => FirstSet::Any,

        Node::Major { major, ai } => match (*major, ai) {
            // An unconstrained integer major is its whole value range, which
            // is the fact that lets `uint` and `nint` be told apart from a
            // narrowed range without consulting the major bits alone.
            (0, HeadSel::Absent) => ints(0, UINT_MAX),
            (1, HeadSel::Absent) => ints(NINT_MIN, -1),
            (2, HeadSel::Absent) => FirstSet::Bytes {
                exact: Box::new([]),
                open: true,
            },
            (3, HeadSel::Absent) => FirstSet::Texts {
                exact: Box::new([]),
                open: true,
            },
            (6, sel) => FirstSet::Tags {
                sel: sel.clone(),
                inner: Box::new(FirstSet::Any),
            },
            (7, sel) => match enumerate_head(sel, 32) {
                Some(values) => FirstSet::Simple {
                    values: values.into_boxed_slice(),
                },
                None => FirstSet::Majors(MajorSet::SIMPLE),
            },
            // An `#0.24`-style constraint is a statement about the head
            // encoding, not about the value, and translating one into the
            // other is arithmetic nothing yet reads. Coarsen.
            (m, _) => FirstSet::Majors(MajorSet::of(m)),
        },

        Node::Lit(lit) => match schema.lit(*lit) {
            Some(Lit::Int(v)) => ints(v as i128, v as i128),
            // A float literal is major 7, and CBOR admits all three widths for
            // it, so the discriminator is "a float" rather than one width.
            Some(Lit::Float(_)) => FirstSet::Simple {
                values: Box::new(FLOAT_AIS),
            },
            Some(Lit::Text(s)) => FirstSet::Texts {
                exact: Box::new([s]),
                open: false,
            },
            Some(Lit::Bytes(s)) => FirstSet::Bytes {
                exact: Box::new([s]),
                open: false,
            },
            None => FirstSet::nothing(),
        },

        Node::Range { lo, hi, inclusive } => {
            match (int_literal(schema, *lo), int_literal(schema, *hi)) {
                (Some(lo), Some(hi)) => {
                    // RFC 8610 §2.2.2.1: "If the lower bound exceeds the upper
                    // bound, the resulting type is the empty set."
                    let hi = if *inclusive { hi } else { hi - 1 };
                    ints(lo, hi)
                }
                _ => FirstSet::Majors(facts.major_of(id)),
            }
        }

        Node::Tag { number, inner } => FirstSet::Tags {
            sel: number.clone(),
            inner: Box::new(first_of(schema, facts, out, visiting, *inner)),
        },

        Node::Choice { arms } => arms.iter().fold(FirstSet::nothing(), |acc, &a| {
            acc.join(&first_of(schema, facts, out, visiting, a))
        }),

        Node::Map(_) | Node::Array(_) => FirstSet::Majors(facts.major_of(id)),

        Node::Enum(group) => group_value_nodes(schema, *group)
            .into_iter()
            .fold(FirstSet::nothing(), |acc, n| {
                acc.join(&first_of(schema, facts, out, visiting, n))
            }),

        Node::Control {
            op,
            target,
            controller,
        } => {
            let base = first_of(schema, facts, out, visiting, *target);
            match op {
                // Both sides must match, and this lattice has no meet, so fall
                // back to A2's intersection rather than claim the target's set.
                CtlOp::Within | CtlOp::And => FirstSet::Majors(facts.major_of(id)),
                // `.eq` against a literal *is* the literal.
                CtlOp::Cmp(CmpOp::Eq) => first_of(schema, facts, out, visiting, *controller),
                CtlOp::Cmp(cmp @ (CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge)) => {
                    narrow_ints(&base, *cmp, int_literal(schema, *controller))
                }
                // Every other operator narrows its target, so the target's set
                // over-approximates the result — which is the safe direction.
                _ => base,
            }
        }

        Node::Ref(rule) => match schema.rule(*rule).map(|r| &r.body) {
            Some(RuleBody::Type(body)) => first_of(schema, facts, out, visiting, *body),
            Some(RuleBody::Group(_)) => FirstSet::Any,
            None => FirstSet::nothing(),
        },

        Node::Unwrap { .. } | Node::Inst { .. } | Node::Param(_) | Node::Unresolved(_) => {
            FirstSet::nothing()
        }
    }
}

/// The integer set `lo..=hi`, empty when reversed.
fn ints(lo: i128, hi: i128) -> FirstSet {
    FirstSet::Ints {
        ranges: if lo > hi {
            Box::new([])
        } else {
            Box::new([(lo, hi)])
        },
    }
}

/// The value of `id` if it is an integer literal.
fn int_literal(schema: &Schema, id: NodeId) -> Option<i128> {
    match schema.node(id)? {
        Node::Lit(lit) => match schema.lit(*lit)? {
            Lit::Int(v) => Some(v as i128),
            _ => None,
        },
        Node::Ref(rule) => match schema.rule(*rule)?.body {
            RuleBody::Type(body) => int_literal(schema, body),
            RuleBody::Group(_) => None,
        },
        _ => None,
    }
}

/// Apply an order comparison against an integer bound to an integer set.
///
/// A non-integer set, or a controller that is not an integer literal, leaves
/// the set alone: the operator still narrows, so the unnarrowed set remains an
/// over-approximation.
fn narrow_ints(base: &FirstSet, cmp: CmpOp, bound: Option<i128>) -> FirstSet {
    let (FirstSet::Ints { ranges }, Some(bound)) = (base, bound) else {
        return base.clone();
    };
    let (lo_limit, hi_limit) = match cmp {
        CmpOp::Lt => (i128::MIN, bound - 1),
        CmpOp::Le => (i128::MIN, bound),
        CmpOp::Gt => (bound + 1, i128::MAX),
        CmpOp::Ge => (bound, i128::MAX),
        CmpOp::Eq | CmpOp::Ne => return base.clone(),
    };
    let kept: Vec<(i128, i128)> = ranges
        .iter()
        .map(|&(lo, hi)| (lo.max(lo_limit), hi.min(hi_limit)))
        .filter(|&(lo, hi)| lo <= hi)
        .collect();
    FirstSet::Ints {
        ranges: kept.into_boxed_slice(),
    }
}

/// Enumerate the numbers a head selector admits, up to `limit` of them.
///
/// `None` when the selector admits more than `limit`, admits everything, or
/// cannot be decided without matching — all three being cases where the caller
/// must coarsen rather than guess.
fn enumerate_head(sel: &HeadSel, limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    collect_head(sel, limit, &mut out)?;
    out.sort_unstable();
    out.dedup();
    Some(out)
}

fn collect_head(sel: &HeadSel, limit: usize, out: &mut Vec<u8>) -> Option<()> {
    match sel {
        HeadSel::Absent | HeadSel::Dynamic(_) => None,
        HeadSel::Exact(v) => {
            out.push(u8::try_from(*v).ok()?);
            Some(())
        }
        HeadSel::Range(lo, hi) => {
            if hi.checked_sub(*lo)? as usize >= limit {
                return None;
            }
            for v in *lo..=*hi {
                out.push(u8::try_from(v).ok()?);
            }
            Some(())
        }
        HeadSel::Set(items) => {
            for item in items.iter() {
                collect_head(item, limit, out)?;
                if out.len() > limit {
                    return None;
                }
            }
            Some(())
        }
    }
}
