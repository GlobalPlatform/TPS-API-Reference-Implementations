/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Schema self-check.
//!
//! Every pass in this pipeline rewrites an arena in place, and the failure mode
//! of a rewrite is not a crash but a *plausible wrong answer*: a handle left
//! pointing at a node another pass replaced, a scaffolding node a pass forgot
//! to eliminate, a rule classified as a group whose body is a type. A generator
//! fed such a schema emits code that compiles and silently accepts or rejects
//! the wrong data.
//!
//! The self-check is therefore the pipeline's main correctness instrument,
//! intended to run after *every* pass in debug builds and in tests, not just
//! once at the end. It checks structural invariants only — that handles resolve,
//! that scaffolding is gone, that kinds and bodies agree — and says nothing
//! about whether the schema means what the author intended. The differential
//! test against the existing matcher is what covers that.
//!
//! See `CDDL_IR_DESIGN.md` §14, which makes "self-check passes after every
//! pass" the gate on the lowering phase.

use std::fmt;

use crate::ir::node::{Entry, EntryBody, HeadSel, Key, Kind, Node, NodeId, RuleBody, RuleId};
use crate::ir::{ChoiceId, GroupId, LitId, Schema, Symbol};

/// A broken structural invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Where the problem is.
    pub at: Location,
    /// What is wrong.
    pub what: String,
}

/// Which arena slot a [`Violation`] concerns.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Location {
    /// A node.
    Node(NodeId),
    /// A group.
    Group(GroupId),
    /// A group choice.
    Choice(ChoiceId),
    /// A rule.
    Rule(RuleId),
    /// The schema as a whole.
    Schema,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.at {
            Location::Node(id) => write!(f, "node {}: {}", id.0, self.what),
            Location::Group(id) => write!(f, "group {}: {}", id.0, self.what),
            Location::Choice(id) => write!(f, "choice {}: {}", id.0, self.what),
            Location::Rule(id) => write!(f, "rule {}: {}", id.0, self.what),
            Location::Schema => write!(f, "schema: {}", self.what),
        }
    }
}

/// How strictly to check.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Strictness {
    /// Check only that handles resolve.
    ///
    /// Appropriate between passes, while scaffolding nodes are still present
    /// by design.
    Handles,
    /// Also check that lowering's scaffolding has been eliminated:
    /// [`Node::Inst`], [`Node::Param`], [`Node::Enum`], [`Node::Unwrap`], and
    /// [`EntryBody::Include`] must all be gone.
    ///
    /// Appropriate after lowering completes.
    Lowered,
}

impl Schema {
    /// Check structural invariants, returning every violation found.
    ///
    /// Collects rather than short-circuits: one stale handle usually produces
    /// several violations, and seeing all of them is what identifies which pass
    /// is at fault.
    pub fn validate(&self, strictness: Strictness) -> Vec<Violation> {
        let mut v = Validator {
            schema: self,
            strictness,
            out: Vec::new(),
            live: Live::default(),
        };
        v.run();
        v.out
    }

    /// Panic if any invariant is broken.
    ///
    /// For use in tests and debug assertions, where a broken invariant is a
    /// defect in this crate rather than anything a user did.
    #[track_caller]
    pub fn assert_valid(&self, strictness: Strictness) {
        let violations = self.validate(strictness);
        if !violations.is_empty() {
            let detail = violations
                .iter()
                .map(Violation::to_string)
                .collect::<Vec<_>>()
                .join("\n  ");
            panic!("schema failed its self-check:\n  {detail}");
        }
    }
}

struct Validator<'a> {
    schema: &'a Schema,
    strictness: Strictness,
    out: Vec<Violation>,
    /// Which nodes and choices are reachable from a rule that can actually be
    /// matched. Empty under [`Strictness::Handles`], which needs no walk.
    live: Live,
}

/// Reachability from the matchable rules.
#[derive(Default)]
struct Live {
    nodes: Vec<bool>,
    groups: Vec<bool>,
    choices: Vec<bool>,
}

impl Live {
    fn node(&self, id: NodeId) -> bool {
        self.nodes.get(id.0 as usize).copied().unwrap_or(false)
    }

    fn choice(&self, id: ChoiceId) -> bool {
        self.choices.get(id.0 as usize).copied().unwrap_or(false)
    }
}

impl Validator<'_> {
    fn fail(&mut self, at: Location, what: impl Into<String>) {
        self.out.push(Violation {
            at,
            what: what.into(),
        });
    }

    fn run(&mut self) {
        if self.strictness == Strictness::Lowered {
            self.live = self.compute_live();
        }
        self.check_rules();
        self.check_nodes();
        self.check_groups();
        self.check_root();
        self.check_facts();
    }

    // ── Reachability ──────────────────────────────────────────────────────────

    /// Mark everything reachable from a rule that can be matched directly.
    ///
    /// Generic templates are excluded. A template's body legitimately still
    /// holds [`Node::Param`] after pass L4, because L4 substitutes into
    /// *copies* and leaves the template itself intact so that diagnostics can
    /// still name it; requiring the template to be scaffolding-free would mean
    /// requiring L4 to destroy the thing it instantiates from.
    ///
    /// Dead nodes are excluded for the same reason. A pass that rewrites a node
    /// in place orphans whatever the old node pointed at, and an orphan is
    /// unreachable by definition, so holding it to the post-lowering invariants
    /// would turn every rewrite into a violation. Dead-node elimination is an
    /// optimization; until it runs, orphans are inert.
    fn compute_live(&self) -> Live {
        let mut live = Live {
            nodes: vec![false; self.schema.node_count()],
            groups: vec![false; self.schema.group_count()],
            choices: vec![false; self.schema.choice_count()],
        };
        // An explicit worklist rather than recursion: the depth here is the
        // nesting depth of a user-supplied document.
        let mut nodes: Vec<NodeId> = Vec::new();
        let mut groups: Vec<GroupId> = Vec::new();
        for (_, rule) in self.schema.rules() {
            if rule.is_template() {
                continue;
            }
            match &rule.body {
                RuleBody::Type(node) => nodes.push(*node),
                RuleBody::Group(group) => groups.push(*group),
            }
        }
        loop {
            if let Some(id) = nodes.pop() {
                self.walk_node(id, &mut live, &mut nodes, &mut groups);
                continue;
            }
            if let Some(id) = groups.pop() {
                self.walk_group(id, &mut live, &mut nodes, &mut groups);
                continue;
            }
            break;
        }
        live
    }

    fn walk_node(
        &self,
        id: NodeId,
        live: &mut Live,
        nodes: &mut Vec<NodeId>,
        groups: &mut Vec<GroupId>,
    ) {
        match live.nodes.get_mut(id.0 as usize) {
            Some(slot) if !*slot => *slot = true,
            // Already seen, or a dangling handle that `check_nodes` reports.
            _ => return,
        }
        let Some(node) = self.schema.node(id) else {
            return;
        };
        match node {
            // A `Ref` is a rule boundary: the referenced rule is walked from
            // the root set in its own right, so following it here would only
            // mark the same nodes twice.
            Node::Any | Node::Lit(_) | Node::Param(_) | Node::Unresolved(_) | Node::Ref(_) => {}
            Node::Major { ai, .. } => walk_head(ai, nodes),
            Node::Range { lo, hi, .. } => {
                nodes.push(*lo);
                nodes.push(*hi);
            }
            Node::Tag { number, inner } => {
                walk_head(number, nodes);
                nodes.push(*inner);
            }
            Node::Choice { arms } => nodes.extend(arms.iter().copied()),
            Node::Map(group) | Node::Array(group) | Node::Enum(group) => groups.push(*group),
            Node::Control {
                target, controller, ..
            } => {
                nodes.push(*target);
                nodes.push(*controller);
            }
            Node::Unwrap { args, .. } | Node::Inst { args, .. } => {
                nodes.extend(args.iter().copied());
            }
        }
    }

    fn walk_group(
        &self,
        id: GroupId,
        live: &mut Live,
        nodes: &mut Vec<NodeId>,
        groups: &mut Vec<GroupId>,
    ) {
        match live.groups.get_mut(id.0 as usize) {
            Some(slot) if !*slot => *slot = true,
            _ => return,
        }
        let Some(group) = self.schema.group(id) else {
            return;
        };
        for &cid in group.choices.iter() {
            match live.choices.get_mut(cid.0 as usize) {
                Some(slot) if !*slot => *slot = true,
                _ => continue,
            }
            let Some(choice) = self.schema.choice(cid) else {
                continue;
            };
            for entry in choice.entries.iter() {
                if let Key::Type(node) = &entry.key {
                    nodes.push(*node);
                }
                match &entry.body {
                    EntryBody::Value(node) => nodes.push(*node),
                    EntryBody::Group(sub) => groups.push(*sub),
                    EntryBody::Include { args, .. } => nodes.extend(args.iter().copied()),
                }
            }
        }
    }

    // ── Rules ─────────────────────────────────────────────────────────────────

    fn check_rules(&mut self) {
        for i in 0..self.schema.rule_count() {
            let id = RuleId(i as u32);
            let Some(rule) = self.schema.rule(id) else {
                self.fail(Location::Rule(id), "rule handle does not resolve");
                continue;
            };
            let (kind, body, name) = (rule.kind, rule.body.clone(), rule.name);
            self.check_symbol(Location::Rule(id), name);

            // A rule's kind and its body only have to agree once lowering has
            // finished. Between passes they legitimately do not: `lower_bodies`
            // creates every rule with a placeholder type body before it lowers
            // any of them, so a group rule is briefly a group with a type body.
            if self.strictness == Strictness::Lowered {
                match (&body, kind) {
                    (RuleBody::Type(node), Kind::Group) => {
                        self.fail(
                            Location::Rule(id),
                            format!(
                                "`{}` is classified as a group but its body is type node {}",
                                self.schema.name(name),
                                node.0
                            ),
                        );
                    }
                    (RuleBody::Group(group), Kind::Type) => {
                        self.fail(
                            Location::Rule(id),
                            format!(
                                "`{}` is classified as a type but its body is group {}",
                                self.schema.name(name),
                                group.0
                            ),
                        );
                    }
                    _ => {}
                }
                if kind == Kind::Unknown {
                    self.fail(
                        Location::Rule(id),
                        format!(
                            "`{}` still has an undecided kind after inference",
                            self.schema.name(name)
                        ),
                    );
                }
            }
            match &body {
                RuleBody::Type(node) => self.check_node_handle(Location::Rule(id), *node),
                RuleBody::Group(group) => self.check_group_handle(Location::Rule(id), *group),
            }
        }
    }

    // ── Nodes ─────────────────────────────────────────────────────────────────

    fn check_nodes(&mut self) {
        for i in 0..self.schema.node_count() {
            let id = NodeId(i as u32);
            let Some(node) = self.schema.node(id).cloned() else {
                self.fail(Location::Node(id), "node handle does not resolve");
                continue;
            };
            let here = Location::Node(id);
            // Scaffolding is only a defect where it can still be reached; see
            // `compute_live`.
            let strict = self.strictness == Strictness::Lowered && self.live.node(id);
            match &node {
                Node::Any => {}
                Node::Lit(lit) => self.check_lit(here, *lit),
                Node::Major { major, ai } => {
                    if *major > 7 {
                        self.fail(here, format!("major type {major} is out of range 0..=7"));
                    }
                    if *major == 6 {
                        // L7 rewrites `#6.N` into a tag node, so a major-type
                        // node for 6 means that normalization was skipped.
                        self.fail(here, "major type 6 must be represented as a tag node");
                    }
                    self.check_head(here, ai);
                }
                Node::Range { lo, hi, .. } => {
                    self.check_node_handle(here, *lo);
                    self.check_node_handle(here, *hi);
                }
                Node::Tag { number, inner } => {
                    self.check_head(here, number);
                    self.check_node_handle(here, *inner);
                }
                Node::Choice { arms } => {
                    for &arm in arms.iter() {
                        self.check_node_handle(here, arm);
                    }
                }
                Node::Map(group) | Node::Array(group) => self.check_group_handle(here, *group),
                Node::Control {
                    target, controller, ..
                } => {
                    self.check_node_handle(here, *target);
                    self.check_node_handle(here, *controller);
                }
                Node::Ref(rule) => self.check_rule_handle(here, *rule),
                Node::Unresolved(sym) => {
                    self.check_symbol(here, *sym);
                    if strict {
                        self.fail(
                            here,
                            format!("name `{}` was never resolved", self.schema.name(*sym)),
                        );
                    }
                }
                Node::Enum(group) => {
                    self.check_group_handle(here, *group);
                    if strict {
                        self.fail(here, "enumeration survived pass L5");
                    }
                }
                Node::Unwrap { rule, args } => {
                    self.check_rule_handle(here, *rule);
                    for &arg in args.iter() {
                        self.check_node_handle(here, arg);
                    }
                    if strict {
                        self.fail(here, "unwrap survived pass L5");
                    }
                }
                Node::Inst { rule, args } => {
                    self.check_rule_handle(here, *rule);
                    for &arg in args.iter() {
                        self.check_node_handle(here, arg);
                    }
                    if strict {
                        self.fail(here, "generic instantiation survived pass L4");
                    }
                }
                Node::Param(pos) => {
                    if strict {
                        self.fail(here, format!("generic parameter {pos} survived pass L4"));
                    }
                }
            }
        }
    }

    fn check_head(&mut self, at: Location, sel: &HeadSel) {
        match sel {
            HeadSel::Dynamic(node) => self.check_node_handle(at, *node),
            HeadSel::Set(items) => {
                if items.is_empty() {
                    self.fail(at, "head-number set is empty, so nothing can match");
                }
                for item in items.iter() {
                    self.check_head(at, item);
                }
            }
            HeadSel::Range(lo, hi) => {
                if lo > hi {
                    self.fail(
                        at,
                        format!("head-number range {lo}..={hi} is empty, so nothing can match"),
                    );
                }
            }
            HeadSel::Absent | HeadSel::Exact(_) => {}
        }
    }

    // ── Groups ────────────────────────────────────────────────────────────────

    fn check_groups(&mut self) {
        for i in 0..self.schema.group_count() {
            let id = GroupId(i as u32);
            let Some(group) = self.schema.group(id).cloned() else {
                self.fail(Location::Group(id), "group handle does not resolve");
                continue;
            };
            for &cid in group.choices.iter() {
                if self.schema.choice(cid).is_none() {
                    self.fail(
                        Location::Group(id),
                        format!("choice handle {} does not resolve", cid.0),
                    );
                }
            }
        }
        for i in 0..self.schema.choice_count() {
            let id = ChoiceId(i as u32);
            let Some(choice) = self.schema.choice(id).cloned() else {
                self.fail(Location::Choice(id), "choice handle does not resolve");
                continue;
            };
            let strict = self.strictness == Strictness::Lowered && self.live.choice(id);
            for entry in choice.entries.iter() {
                self.check_entry(Location::Choice(id), entry, strict);
            }
        }
    }

    fn check_entry(&mut self, at: Location, entry: &Entry, strict: bool) {
        match &entry.key {
            Key::None => {}
            Key::Lit(lit) => self.check_lit(at, *lit),
            Key::Type(node) => self.check_node_handle(at, *node),
        }
        match &entry.body {
            EntryBody::Value(node) => self.check_node_handle(at, *node),
            EntryBody::Group(group) => self.check_group_handle(at, *group),
            EntryBody::Include { rule, args, .. } => {
                self.check_rule_handle(at, *rule);
                for &arg in args.iter() {
                    self.check_node_handle(at, arg);
                }
                if strict {
                    self.fail(at, "group inclusion survived pass L5");
                }
            }
        }
        // An unsatisfiable occurrence is deliberately *not* checked here.
        // RFC 8610 §3.2's grammar admits `3*2`, so it is something an author
        // can write, and the IR's job is to represent it faithfully — as an
        // entry that matches nothing, which is the same situation as an empty
        // type choice. Treating it as a broken invariant would make this
        // self-check panic a debug build on valid input. Telling the author it
        // is pointless is a diagnostic, not a structural check.
        //
        // RFC 8610 §3.5.4 makes the cut operator a property of a *member key*;
        // an entry with no key has no key match to commit to.
        if entry.cut && matches!(entry.key, Key::None) {
            self.fail(at, "entry has a cut but no member key");
        }
        if self.schema.span_of(entry.prov).is_none()
            && self.schema.provenance().get(entry.prov).is_none()
        {
            self.fail(at, "entry provenance handle does not resolve");
        }
    }

    // ── Cross-cutting ─────────────────────────────────────────────────────────

    fn check_root(&mut self) {
        if let Some(root) = self.schema.root() {
            if self.schema.rule(root).is_none() {
                self.fail(Location::Schema, "root rule handle does not resolve");
            } else if self
                .schema
                .rule(root)
                .is_some_and(crate::ir::RuleDef::is_template)
            {
                self.fail(
                    Location::Schema,
                    "root rule is a generic template, which cannot be matched directly",
                );
            }
        }
    }

    fn check_facts(&mut self) {
        let facts = self.schema.facts();
        if !facts.is_computed() {
            return;
        }
        if facts.scc_of.len() != self.schema.rule_count() {
            self.fail(
                Location::Schema,
                format!(
                    "component map covers {} rules but the schema has {}",
                    facts.scc_of.len(),
                    self.schema.rule_count()
                ),
            );
        }
        if facts.recursive.len() != self.schema.rule_count() {
            self.fail(
                Location::Schema,
                format!(
                    "recursion map covers {} rules but the schema has {}",
                    facts.recursive.len(),
                    self.schema.rule_count()
                ),
            );
        }
        let total: usize = facts.sccs.iter().map(Vec::len).sum();
        if total != self.schema.rule_count() {
            self.fail(
                Location::Schema,
                format!(
                    "components hold {total} rules but the schema has {}",
                    self.schema.rule_count()
                ),
            );
        }
    }

    // ── Handle checks ─────────────────────────────────────────────────────────

    fn check_node_handle(&mut self, at: Location, id: NodeId) {
        if self.schema.node(id).is_none() {
            self.fail(at, format!("node handle {} does not resolve", id.0));
        }
    }

    fn check_group_handle(&mut self, at: Location, id: GroupId) {
        if self.schema.group(id).is_none() {
            self.fail(at, format!("group handle {} does not resolve", id.0));
        }
    }

    fn check_rule_handle(&mut self, at: Location, id: RuleId) {
        if self.schema.rule(id).is_none() {
            self.fail(at, format!("rule handle {} does not resolve", id.0));
        }
    }

    fn check_lit(&mut self, at: Location, id: LitId) {
        match self.schema.lit(id) {
            None => self.fail(at, format!("literal handle {} does not resolve", id.0)),
            Some(crate::ir::Lit::Text(s)) | Some(crate::ir::Lit::Bytes(s)) => {
                if self.schema.bytes(s).is_none() {
                    self.fail(at, format!("string handle {} does not resolve", s.0));
                }
            }
            Some(_) => {}
        }
    }

    fn check_symbol(&mut self, at: Location, sym: Symbol) {
        if self.schema.name(sym) == "<invalid-symbol>" {
            self.fail(at, format!("symbol handle {} does not resolve", sym.0));
        }
    }
}

/// Collect the node handles a head selector refers to.
///
/// Free-standing rather than a method because a selector is a self-contained
/// tree: `#6.<(1 / 2)>` nests selectors inside one another, but none of them
/// reaches back into the schema.
fn walk_head(sel: &HeadSel, nodes: &mut Vec<NodeId>) {
    match sel {
        HeadSel::Dynamic(node) => nodes.push(*node),
        HeadSel::Set(items) => {
            for item in items.iter() {
                walk_head(item, nodes);
            }
        }
        HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(_, _) => {}
    }
}
