/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The analysis passes: A1 here, A2–A6 in the submodules.
//!
//! A1 is strongly connected components of the rule reference graph, and it
//! comes first because almost every later analysis is a fixpoint over that
//! graph: which major types a rule can start with, whether it can match
//! nothing, how large its decoded form is. Running those fixpoints component by
//! component, in reverse topological order, means each one converges in a
//! single pass over the acyclic parts of the graph and iterates only within a
//! cycle.
//!
//! Recursion is also the fact that gates inlining. CDDL permits it — RFC 8610
//! §3.1's own example is `[* tree]` inside `tree` — so a compiler that inlines
//! without consulting this analysis does not terminate.
//!
//! Every pass here is a pure function of the schema. That is what makes
//! [`Facts`] safe to cache and blunt to invalidate, and it is what the
//! pass-isolation gate in `tests/ir_optimize.rs` relies on: running an
//! optimization twice, or running the analyses again between optimizations,
//! must not change the answer.
//!
//! See `CDDL_IR_DESIGN.md` §9.

mod empty;
mod layout;
mod shape;

use crate::ir::node::{EntryBody, HeadSel, Key, Node, NodeId, RuleBody, RuleId};
use crate::ir::{Facts, GroupId, Schema};

/// Compute derived facts for `schema`.
///
/// The order is forced by the dependencies stated in `CDDL_IR_DESIGN.md` §9:
/// A2 and A3 need A1's components to coarsen a cycle rather than diverge in it,
/// A4 reads A2's major sets to decide that an intersection is empty, and A5/A6
/// need A1 again to answer a borrowing question inside a cycle.
pub(super) fn compute(schema: &Schema) -> Facts {
    let graph = reference_graph(schema);
    let (sccs, scc_of) = tarjan(&graph);
    let recursive = mark_recursive(&graph, &sccs, &scc_of);
    let refs = reference_counts(schema);
    let mut facts = Facts {
        sccs,
        scc_of,
        recursive,
        refs,
        ..Facts::default()
    };
    shape::compute(schema, &mut facts);
    empty::compute(schema, &mut facts);
    layout::compute(schema, &mut facts);
    facts
}

/// Recompute derived facts for `schema`, replacing whatever it held.
pub fn analyse(schema: &mut Schema) {
    let facts = compute(schema);
    schema.set_facts(facts);
}

// ─── Reference graph ──────────────────────────────────────────────────────────

/// For each rule, the rules its body refers to.
///
/// Edges are collected from every position a rule handle can occupy — type
/// references, generic instantiations that monomorphization left in place,
/// group entries, member keys, dynamic head numbers — because a missed edge
/// reports a recursive rule as acyclic, which is the direction that breaks
/// termination rather than merely costing precision.
fn reference_graph(schema: &Schema) -> Vec<Vec<RuleId>> {
    let mut out = vec![Vec::new(); schema.rule_count()];
    // The visited marks are generation-stamped rather than cleared per rule:
    // a schema with thousands of rules and thousands of nodes would otherwise
    // spend quadratic time zeroing them.
    let mut marks = Marks {
        nodes: vec![0; schema.node_count()],
        groups: vec![0; schema.group_count()],
        generation: 0,
    };
    for (id, rule) in schema.rules() {
        let mut edges = Vec::new();
        marks.generation += 1;
        match &rule.body {
            RuleBody::Type(node) => walk_node(schema, *node, &mut edges, &mut marks),
            RuleBody::Group(group) => walk_group(schema, *group, &mut edges, &mut marks),
        }
        edges.sort_unstable();
        edges.dedup();
        out[id.0 as usize] = edges;
    }
    out
}

/// Visited marks for one rule's walk, stamped with a generation so that the
/// next rule's walk needs no clearing.
struct Marks {
    nodes: Vec<u32>,
    groups: Vec<u32>,
    generation: u32,
}

impl Marks {
    /// Mark `idx` in `slots`, returning whether it was not already marked for
    /// this generation. An out-of-range index counts as already visited, so a
    /// dangling handle ends the walk; `Schema::validate` is what reports it.
    fn visit(slots: &mut [u32], idx: usize, generation: u32) -> bool {
        match slots.get_mut(idx) {
            Some(slot) if *slot != generation => {
                *slot = generation;
                true
            }
            _ => false,
        }
    }
}

fn walk_node(schema: &Schema, id: NodeId, edges: &mut Vec<RuleId>, marks: &mut Marks) {
    if !Marks::visit(&mut marks.nodes, id.0 as usize, marks.generation) {
        return;
    }
    let Some(node) = schema.node(id) else { return };
    match node {
        Node::Any | Node::Lit(_) | Node::Param(_) | Node::Unresolved(_) => {}
        Node::Ref(rule) => edges.push(*rule),
        Node::Inst { rule, args } => {
            // Monomorphization should have removed these; an `Inst` that
            // survived is still a reference, and counting it keeps the
            // recursion analysis conservative.
            edges.push(*rule);
            for &arg in args.iter() {
                walk_node(schema, arg, edges, marks);
            }
        }
        Node::Unwrap { rule, args } => {
            edges.push(*rule);
            for &arg in args.iter() {
                walk_node(schema, arg, edges, marks);
            }
        }
        Node::Major { ai, .. } => walk_head(schema, ai, edges, marks),
        Node::Range { lo, hi, .. } => {
            walk_node(schema, *lo, edges, marks);
            walk_node(schema, *hi, edges, marks);
        }
        Node::Tag { number, inner } => {
            walk_head(schema, number, edges, marks);
            walk_node(schema, *inner, edges, marks);
        }
        Node::Choice { arms } => {
            for &arm in arms.iter() {
                walk_node(schema, arm, edges, marks);
            }
        }
        Node::Map(group) | Node::Array(group) | Node::Enum(group) => {
            walk_group(schema, *group, edges, marks)
        }
        Node::Control {
            target, controller, ..
        } => {
            walk_node(schema, *target, edges, marks);
            walk_node(schema, *controller, edges, marks);
        }
    }
}

fn walk_head(schema: &Schema, sel: &HeadSel, edges: &mut Vec<RuleId>, marks: &mut Marks) {
    match sel {
        HeadSel::Dynamic(node) => walk_node(schema, *node, edges, marks),
        HeadSel::Set(items) => {
            for item in items.iter() {
                walk_head(schema, item, edges, marks);
            }
        }
        _ => {}
    }
}

fn walk_group(schema: &Schema, id: GroupId, edges: &mut Vec<RuleId>, marks: &mut Marks) {
    if !Marks::visit(&mut marks.groups, id.0 as usize, marks.generation) {
        return;
    }
    let Some(group) = schema.group(id) else {
        return;
    };
    for &cid in group.choices.iter() {
        let Some(choice) = schema.choice(cid) else {
            continue;
        };
        for entry in choice.entries.iter() {
            if let Key::Type(node) = &entry.key {
                walk_node(schema, *node, edges, marks);
            }
            match &entry.body {
                EntryBody::Value(node) => walk_node(schema, *node, edges, marks),
                EntryBody::Group(sub) => walk_group(schema, *sub, edges, marks),
                EntryBody::Include { rule, args, .. } => {
                    edges.push(*rule);
                    for &arg in args.iter() {
                        walk_node(schema, arg, edges, marks);
                    }
                }
            }
        }
    }
}

// ─── Reference counts ─────────────────────────────────────────────────────────

/// For each rule, how many positions in the schema refer to it.
///
/// Distinct from the reference graph, which dedups edges per referring rule
/// because Tarjan needs an adjacency list rather than a multiset. Inlining (O8)
/// needs the multiset: a rule referred to from one position can be inlined
/// without growing the schema, and one referred to from twenty cannot.
///
/// Counted over the whole arena rather than by walking from the root, so a node
/// that an in-place rewrite orphaned still contributes. That over-counts, which
/// is the direction that suppresses inlining rather than licensing it; dead-node
/// elimination is what makes the count tight.
fn reference_counts(schema: &Schema) -> Vec<u32> {
    let mut counts = vec![0u32; schema.rule_count()];
    let mut bump = |rule: RuleId| {
        if let Some(slot) = counts.get_mut(rule.0 as usize) {
            *slot = slot.saturating_add(1);
        }
    };
    for node in schema.nodes() {
        match node {
            Node::Ref(rule) | Node::Unwrap { rule, .. } | Node::Inst { rule, .. } => bump(*rule),
            _ => {}
        }
    }
    for choice in schema.choices() {
        for entry in choice.entries.iter() {
            if let EntryBody::Include { rule, .. } = &entry.body {
                bump(*rule);
            }
        }
    }
    counts
}

// ─── Tarjan ───────────────────────────────────────────────────────────────────

/// Tarjan's strongly-connected-components algorithm, iterative.
///
/// Iterative rather than recursive because the recursion depth is the length of
/// the longest reference chain in a user-supplied document, and a deeply
/// chained schema must produce a diagnostic rather than overflow the stack.
///
/// Tarjan emits components in reverse topological order of the condensation,
/// which is the order the later fixpoint analyses want, so no separate
/// topological sort is needed.
fn tarjan(graph: &[Vec<RuleId>]) -> (Vec<Vec<RuleId>>, Vec<usize>) {
    const UNVISITED: u32 = u32::MAX;
    let n = graph.len();
    let mut index = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut sccs: Vec<Vec<RuleId>> = Vec::new();
    let mut scc_of = vec![usize::MAX; n];
    let mut next_index = 0u32;

    // Each frame is a node plus how many of its edges have been followed.
    let mut frames: Vec<(usize, usize)> = Vec::new();

    for root in 0..n {
        if index[root] != UNVISITED {
            continue;
        }
        frames.push((root, 0));
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;

        while let Some(&(v, edge)) = frames.last() {
            if edge < graph[v].len() {
                frames.last_mut().expect("frames is non-empty").1 = edge + 1;
                let w = graph[v][edge].0 as usize;
                if w >= n {
                    continue; // dangling rule handle
                }
                if index[w] == UNVISITED {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    frames.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                frames.pop();
                if let Some(&(parent, _)) = frames.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut component = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        scc_of[w] = sccs.len();
                        component.push(RuleId(w as u32));
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(component);
                }
            }
        }
    }

    (sccs, scc_of)
}

/// Mark every rule that participates in recursion.
///
/// A rule is recursive if it is in a component of more than one rule, or if it
/// refers to itself directly. The second test is needed because Tarjan puts a
/// self-looping rule in a component of one.
fn mark_recursive(graph: &[Vec<RuleId>], sccs: &[Vec<RuleId>], scc_of: &[usize]) -> Vec<bool> {
    let mut recursive = vec![false; graph.len()];
    for (i, edges) in graph.iter().enumerate() {
        let component_size = scc_of
            .get(i)
            .and_then(|&c| sccs.get(c))
            .map(Vec::len)
            .unwrap_or(1);
        recursive[i] = component_size > 1 || edges.iter().any(|e| e.0 as usize == i);
    }
    recursive
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::lower;
    use crate::{build_cddl, lex};

    fn schema_of(src: &str) -> Schema {
        let pairs = lex(src).expect("test source must lex");
        let cddl = build_cddl(pairs).expect("test source must parse");
        lower::lower_with_options(
            &cddl,
            &lower::LowerOptions {
                include_prelude: false,
                ..Default::default()
            },
        )
        .schema
    }

    #[test]
    fn an_acyclic_schema_has_no_recursive_rules() {
        let s = schema_of("a = [b]\nb = [c]\nc = 1");
        for (id, _) in s.rules() {
            assert!(
                !s.facts().is_recursive(id),
                "`{}` should not be recursive",
                s.name(s.rule(id).expect("rule exists").name)
            );
        }
    }

    #[test]
    fn a_self_referential_rule_is_recursive() {
        let s = schema_of("tree = [1, * tree]");
        let id = s.lookup("tree").expect("rule defined");
        assert!(s.facts().is_recursive(id));
    }

    #[test]
    fn mutual_recursion_puts_both_rules_in_one_component() {
        let s = schema_of("a = [b]\nb = [a]");
        let a = s.lookup("a").expect("rule defined");
        let b = s.lookup("b").expect("rule defined");
        assert!(s.facts().is_recursive(a));
        assert!(s.facts().is_recursive(b));
        assert_eq!(s.facts().component_of(a), s.facts().component_of(b));
    }

    #[test]
    fn components_come_out_in_reverse_topological_order() {
        // `a` refers to `b`, so `b`'s component must be emitted first for a
        // fixpoint over the condensation to converge in one pass.
        let s = schema_of("a = [b]\nb = 1");
        let a = s.lookup("a").expect("rule defined");
        let b = s.lookup("b").expect("rule defined");
        let facts = s.facts();
        assert!(
            facts.component_of(b) < facts.component_of(a),
            "referenced rules must precede their referrers"
        );
    }

    #[test]
    fn facts_are_invalidated_by_a_node_change() {
        let mut s = schema_of("a = 1");
        assert!(s.facts().is_computed());
        let id = s.lookup("a").expect("rule defined");
        let RuleBody::Type(node) = s.rule(id).expect("rule exists").body else {
            panic!("`a` is a type rule");
        };
        s.replace_node(node, Node::Any);
        assert!(!s.facts().is_computed());
        // And a caller asking about recursion gets the conservative answer.
        assert!(s.facts().is_recursive(id));
    }

    #[test]
    fn a_deep_chain_does_not_overflow_the_stack() {
        // The analysis walk is iterative at the rule level; the per-rule node
        // walk is bounded by the parser's own nesting limit.
        let mut src = String::new();
        for i in 0..2000 {
            src.push_str(&format!("r{i} = [r{}]\n", i + 1));
        }
        src.push_str("r2000 = 1\n");
        let s = schema_of(&src);
        assert_eq!(s.rule_count(), 2001);
        assert!(s.facts().is_computed());
        let first = s.lookup("r0").expect("rule defined");
        assert!(!s.facts().is_recursive(first));
    }
}
