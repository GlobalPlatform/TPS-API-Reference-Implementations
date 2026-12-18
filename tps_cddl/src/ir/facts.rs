/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Derived facts about a [`Schema`](crate::ir::Schema), and the lattices they
//! live in.
//!
//! Facts are kept beside the arenas rather than inside the nodes, for the
//! reason `CDDL_IR_DESIGN.md` §7.2.1 gives for match plans: a node that carried
//! its own analysis results would make two structurally identical subtrees
//! unequal, which defeats hash-consing and makes the serialized form depend on
//! which analyses had run.
//!
//! Every lattice here is ordered so that **more** means **less certain**. A
//! missing fact therefore has to read as the top element — [`MajorSet::ALL`],
//! [`FirstSet::Any`], a borrowing [`Layout`] — because the alternative turns a
//! missing analysis into a miscompilation rather than a lost optimization. The
//! accessors on [`Facts`] are the only supported way to read a fact, and they
//! are what applies that default.
//!
//! See `CDDL_IR_DESIGN.md` §7.4 and §9.

use crate::ir::node::{GroupId, HeadSel, LitId, NodeId, RuleId, StrId};

// ─── Major-type sets (A2) ─────────────────────────────────────────────────────

/// A set over the eight CBOR major types.
///
/// A `u8` bitset, which is what makes a disjointness test a single `&` — the
/// operation choice determinization (O5) performs once per pair of arms.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub struct MajorSet(u8);

impl MajorSet {
    /// The set no data item belongs to.
    pub const EMPTY: MajorSet = MajorSet(0);
    /// The set every data item belongs to.
    pub const ALL: MajorSet = MajorSet(0xFF);
    /// Major types 0 and 1: the two integer majors.
    pub const INTS: MajorSet = MajorSet(0b0000_0011);
    /// Major type 7, which carries `false`, `true`, `null`, `undefined`, the
    /// other simple values, and every float width.
    pub const SIMPLE: MajorSet = MajorSet(0b1000_0000);

    /// The singleton set containing `major`, or [`MajorSet::EMPTY`] if `major`
    /// is out of range.
    pub fn of(major: u8) -> Self {
        if major < 8 {
            MajorSet(1 << major)
        } else {
            MajorSet::EMPTY
        }
    }

    /// Whether `major` is in this set.
    pub fn contains(self, major: u8) -> bool {
        major < 8 && self.0 & (1 << major) != 0
    }

    /// The union of two sets.
    pub fn union(self, other: MajorSet) -> Self {
        MajorSet(self.0 | other.0)
    }

    /// The intersection of two sets.
    pub fn intersect(self, other: MajorSet) -> Self {
        MajorSet(self.0 & other.0)
    }

    /// Whether no data item is in this set.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether no data item is in both sets.
    pub fn is_disjoint(self, other: MajorSet) -> bool {
        self.0 & other.0 == 0
    }

    /// Whether this set holds exactly one major type, and which.
    pub fn single(self) -> Option<u8> {
        if self.0.count_ones() == 1 {
            Some(self.0.trailing_zeros() as u8)
        } else {
            None
        }
    }

    /// The raw bits, for serialization.
    pub fn bits(self) -> u8 {
        self.0
    }

    /// Rebuild from raw bits.
    pub fn from_bits(bits: u8) -> Self {
        MajorSet(bits)
    }

    /// The major types in this set, ascending.
    pub fn iter(self) -> impl Iterator<Item = u8> {
        (0u8..8).filter(move |&m| self.contains(m))
    }
}

// ─── First sets (A3) ──────────────────────────────────────────────────────────

/// A refinement of [`MajorSet`] with whatever further discrimination the schema
/// makes available.
///
/// This is the generalization of `cbor_check`'s `type2_major_key`, which
/// returns a string tag and can therefore only compare for equality. A lattice
/// with an intersection and an emptiness test is what lets O5 *prove* two
/// choice arms distinguishable instead of guessing from a tag.
///
/// Its soundness condition runs one way only: [`FirstSet::is_disjoint`] may
/// answer `false` for sets that are in fact disjoint, and must never answer
/// `true` for sets that are not. Everything that reads a first set is choosing
/// between a jump table and an ordered scan, and an ordered scan is always
/// correct (`CDDL_IR_DESIGN.md` §10).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum FirstSet {
    /// Nothing finer than a set of major types is known.
    Majors(MajorSet),
    /// Integers in the given inclusive ranges, which are disjoint and
    /// ascending. `i128` rather than `i64` because CDDL's integer majors cover
    /// `-2**64 ..= 2**64 - 1`, which neither signed 64-bit bound holds.
    Ints {
        /// The ranges, disjoint and ascending.
        ranges: Box<[(i128, i128)]>,
    },
    /// Text strings: these exact payloads, plus any other if `open`.
    Texts {
        /// Exactly-matched payloads, ascending by handle.
        exact: Box<[StrId]>,
        /// Whether payloads outside `exact` can match.
        open: bool,
    },
    /// Byte strings, read as [`FirstSet::Texts`].
    Bytes {
        /// Exactly-matched payloads, ascending by handle.
        exact: Box<[StrId]>,
        /// Whether payloads outside `exact` can match.
        open: bool,
    },
    /// A tagged item: the tag number selector, and the first set of what it
    /// wraps.
    Tags {
        /// Which tag numbers are admitted.
        sel: HeadSel,
        /// The tagged type's first set.
        inner: Box<FirstSet>,
    },
    /// Major type 7, restricted to these additional-information values —
    /// 20/21 for the booleans, 22 for `null`, 23 for `undefined`, 25/26/27 for
    /// the three float widths.
    Simple {
        /// The admitted additional-information values, ascending.
        values: Box<[u8]>,
    },
    /// Any data item at all.
    ///
    /// The default, because a missing first set has to read as the top of the
    /// lattice: every consumer that cannot narrow falls back to an ordered
    /// scan, which is always correct.
    #[default]
    Any,
}

impl FirstSet {
    /// The set nothing matches.
    pub fn nothing() -> Self {
        FirstSet::Majors(MajorSet::EMPTY)
    }

    /// The major types this set projects onto.
    pub fn majors(&self) -> MajorSet {
        match self {
            FirstSet::Majors(m) => *m,
            FirstSet::Ints { ranges } => {
                let mut m = MajorSet::EMPTY;
                for &(lo, hi) in ranges.iter() {
                    if hi >= 0 {
                        m = m.union(MajorSet::of(0));
                    }
                    if lo < 0 {
                        m = m.union(MajorSet::of(1));
                    }
                }
                m
            }
            FirstSet::Texts { exact, open } => {
                if exact.is_empty() && !open {
                    MajorSet::EMPTY
                } else {
                    MajorSet::of(3)
                }
            }
            FirstSet::Bytes { exact, open } => {
                if exact.is_empty() && !open {
                    MajorSet::EMPTY
                } else {
                    MajorSet::of(2)
                }
            }
            FirstSet::Tags { .. } => MajorSet::of(6),
            FirstSet::Simple { values } => {
                if values.is_empty() {
                    MajorSet::EMPTY
                } else {
                    MajorSet::SIMPLE
                }
            }
            FirstSet::Any => MajorSet::ALL,
        }
    }

    /// Whether this set is provably empty.
    pub fn is_empty(&self) -> bool {
        match self {
            FirstSet::Majors(m) => m.is_empty(),
            FirstSet::Ints { ranges } => ranges.iter().all(|&(lo, hi)| lo > hi),
            FirstSet::Texts { exact, open } | FirstSet::Bytes { exact, open } => {
                exact.is_empty() && !open
            }
            FirstSet::Tags { inner, .. } => inner.is_empty(),
            FirstSet::Simple { values } => values.is_empty(),
            FirstSet::Any => false,
        }
    }

    /// The least element of this lattice that contains both sets.
    ///
    /// Two sets of the same shape join within that shape, which is what keeps
    /// `1 / 2 / 3` an integer set rather than collapsing to "some integer".
    /// Anything else joins to the union of the major projections, because this
    /// lattice has no product shape to hold "an integer or a text string" and
    /// inventing one would buy precision nothing reads.
    pub fn join(&self, other: &FirstSet) -> FirstSet {
        if self.is_empty() {
            return other.clone();
        }
        if other.is_empty() {
            return self.clone();
        }
        match (self, other) {
            (FirstSet::Any, _) | (_, FirstSet::Any) => FirstSet::Any,

            (FirstSet::Ints { ranges: a }, FirstSet::Ints { ranges: b }) => {
                let mut all: Vec<(i128, i128)> = a
                    .iter()
                    .chain(b.iter())
                    .copied()
                    .filter(|r| r.0 <= r.1)
                    .collect();
                all.sort_unstable();
                let mut merged: Vec<(i128, i128)> = Vec::with_capacity(all.len());
                for (lo, hi) in all {
                    match merged.last_mut() {
                        // `lo <= last.1 + 1` merges touching ranges as well as
                        // overlapping ones, so `0..1 / 2..3` is one range and
                        // the disjointness test stays sharp.
                        Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                        _ => merged.push((lo, hi)),
                    }
                }
                FirstSet::Ints {
                    ranges: merged.into_boxed_slice(),
                }
            }

            (FirstSet::Texts { exact: a, open: ao }, FirstSet::Texts { exact: b, open: bo }) => {
                FirstSet::Texts {
                    exact: merge_handles(a, b),
                    open: *ao || *bo,
                }
            }

            (FirstSet::Bytes { exact: a, open: ao }, FirstSet::Bytes { exact: b, open: bo }) => {
                FirstSet::Bytes {
                    exact: merge_handles(a, b),
                    open: *ao || *bo,
                }
            }

            (FirstSet::Simple { values: a }, FirstSet::Simple { values: b }) => {
                let mut values: Vec<u8> = a.iter().chain(b.iter()).copied().collect();
                values.sort_unstable();
                values.dedup();
                FirstSet::Simple {
                    values: values.into_boxed_slice(),
                }
            }

            // Two tags join only when they agree on the number; otherwise the
            // selectors would have to join too, and `HeadSel::Set` of two
            // selectors with different inner types is not a thing this lattice
            // can say.
            (FirstSet::Tags { sel: a, inner: ai }, FirstSet::Tags { sel: b, inner: bi })
                if a == b =>
            {
                FirstSet::Tags {
                    sel: a.clone(),
                    inner: Box::new(ai.join(bi)),
                }
            }

            _ => FirstSet::Majors(self.majors().union(other.majors())),
        }
    }

    /// Whether no data item is in both sets.
    ///
    /// Answers `false` whenever disjointness cannot be shown, which is the only
    /// safe direction: see the type's own documentation.
    pub fn is_disjoint(&self, other: &FirstSet) -> bool {
        if self.is_empty() || other.is_empty() {
            return true;
        }
        if self.majors().is_disjoint(other.majors()) {
            return true;
        }
        match (self, other) {
            (FirstSet::Ints { ranges: a }, FirstSet::Ints { ranges: b }) => !a
                .iter()
                .any(|&(alo, ahi)| b.iter().any(|&(blo, bhi)| alo <= bhi && blo <= ahi)),

            (FirstSet::Texts { exact: a, open: ao }, FirstSet::Texts { exact: b, open: bo })
            | (FirstSet::Bytes { exact: a, open: ao }, FirstSet::Bytes { exact: b, open: bo }) => {
                // An open set admits payloads the other side cannot enumerate,
                // so only two closed sets can be shown disjoint by comparing
                // them. Payloads are interned, so handle equality is byte
                // equality.
                !ao && !bo && !a.iter().any(|x| b.contains(x))
            }

            (FirstSet::Tags { sel: a, inner: ai }, FirstSet::Tags { sel: b, inner: bi }) => {
                head_disjoint(a, b) || ai.is_disjoint(bi)
            }

            (FirstSet::Simple { values: a }, FirstSet::Simple { values: b }) => {
                !a.iter().any(|x| b.contains(x))
            }

            _ => false,
        }
    }
}

/// The sorted union of two interned-handle sets.
fn merge_handles(a: &[StrId], b: &[StrId]) -> Box<[StrId]> {
    let mut all: Vec<StrId> = a.iter().chain(b.iter()).copied().collect();
    all.sort_unstable();
    all.dedup();
    all.into_boxed_slice()
}

/// Whether two head-number selectors admit no common number.
///
/// [`HeadSel::Absent`] admits every number and [`HeadSel::Dynamic`] cannot be
/// decided without matching, so both answer `false` — the conservative
/// direction, and the reason a non-literal tag number defeats tag dispatch
/// (`CDDL_IR_DESIGN.md` §12 S5).
pub fn head_disjoint(a: &HeadSel, b: &HeadSel) -> bool {
    match (a, b) {
        (HeadSel::Absent, _) | (_, HeadSel::Absent) => false,
        (HeadSel::Dynamic(_), _) | (_, HeadSel::Dynamic(_)) => false,
        (HeadSel::Set(items), other) => items.iter().all(|i| head_disjoint(i, other)),
        (other, HeadSel::Set(items)) => items.iter().all(|i| head_disjoint(other, i)),
        (HeadSel::Exact(x), HeadSel::Exact(y)) => x != y,
        (HeadSel::Exact(x), HeadSel::Range(lo, hi))
        | (HeadSel::Range(lo, hi), HeadSel::Exact(x)) => !(lo <= x && x <= hi),
        (HeadSel::Range(alo, ahi), HeadSel::Range(blo, bhi)) => alo > bhi || blo > ahi,
    }
}

// ─── Layout (A5) ──────────────────────────────────────────────────────────────

/// How a rule's decoded form is shaped, and whether it borrows the input.
///
/// This is the exact replacement for `gen_common::rule_needs_lifetime`, which
/// walks the graph afresh per field and returns `false` on a cycle. Returning
/// `false` there is unsound in the direction that matters: a recursive rule
/// that reaches a text or byte string does need a lifetime, and the generator
/// emits a type that will not compile. As a least fixpoint the same question is
/// answered once, and correctly, for a cycle.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct Layout {
    /// Whether the decoded form holds a reference into the input buffer.
    pub borrows: bool,
    /// The shape the decoded form takes.
    pub repr: Repr,
}

impl Layout {
    /// The layout to assume when the analysis has not run: borrows, shape
    /// unknown. Both fields are the pessimistic choice, so a backend that
    /// reads this emits a type that compiles rather than one that does not.
    pub const UNKNOWN: Layout = Layout {
        borrows: true,
        repr: Repr::Opaque,
    };
}

impl Default for Layout {
    fn default() -> Self {
        Layout::UNKNOWN
    }
}

/// The shape of a decoded value, coarse enough to choose a Rust form.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Repr {
    /// Exactly one inhabitant: a literal, or a type with a single value.
    Unit,
    /// A number, boolean, `null`, or other simple value, held by value.
    Scalar,
    /// A byte string.
    Bytes,
    /// A text string.
    Text,
    /// A sequence whose elements share one type.
    Seq,
    /// A fixed set of named or positional fields.
    Struct,
    /// A choice between shapes.
    Enum,
    /// Not determined: `#`, an unknown control operator, or lowering
    /// scaffolding.
    Opaque,
}

// ─── Size estimates (A6) ──────────────────────────────────────────────────────

/// A cost estimate for a node's subtree, used to decide inlining (O8).
///
/// Deliberately a *code* cost rather than an encoded-size bound. Encoded-size
/// bounds are a different analysis with a different consumer — an encoder
/// sizing its output buffer — and computing them here, where nothing reads
/// them, would mean maintaining arithmetic no test can justify. Phase 5 is
/// where they earn their place.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default)]
pub struct SizeHint {
    /// Nodes in the subtree, counting shared nodes once per reaching path and
    /// saturating rather than wrapping. References are *not* followed, so this
    /// is the cost of the node's own body, not of everything it can reach.
    pub nodes: u32,
    /// Nesting depth of the subtree, saturating.
    pub depth: u16,
}

impl SizeHint {
    /// A leaf: one node, no nesting.
    pub const LEAF: SizeHint = SizeHint { nodes: 1, depth: 1 };
    /// The estimate to assume when the analysis has not run — too large to
    /// inline, so a missing analysis costs code size rather than termination.
    pub const UNKNOWN: SizeHint = SizeHint {
        nodes: u32::MAX,
        depth: u16::MAX,
    };

    /// This node plus the given children.
    pub fn over(children: impl IntoIterator<Item = SizeHint>) -> Self {
        let mut nodes = 1u32;
        let mut depth = 0u16;
        for c in children {
            nodes = nodes.saturating_add(c.nodes);
            depth = depth.max(c.depth);
        }
        SizeHint {
            nodes,
            depth: depth.saturating_add(1),
        }
    }
}

// ─── Facts ────────────────────────────────────────────────────────────────────

/// Derived facts about a [`Schema`](crate::ir::Schema), computed by the
/// analysis passes.
///
/// Facts are cached alongside the schema rather than recomputed per query, and
/// are invalidated wholesale by any transformation. That is deliberately blunt:
/// a stale fact is a miscompilation, whereas a recomputed one costs a linear
/// pass over an arena.
///
/// Read them through the accessors, not the fields. The fields are public
/// because serialization and the analysis passes need them, but every one of
/// them is also legitimately *empty* — on an un-analysed schema, and on one
/// whose facts a rewrite has just invalidated — and the accessors are where the
/// safe default for that case lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Strongly connected components of the rule reference graph, in reverse
    /// topological order — every component precedes the components that
    /// reference it. Computed by analysis A1.
    pub sccs: Vec<Vec<RuleId>>,
    /// For each rule, the index of its component in [`Facts::sccs`], or
    /// `usize::MAX` if A1 has not run.
    pub scc_of: Vec<usize>,
    /// Whether each rule participates in recursion, either by being in a
    /// non-trivial component or by referring to itself.
    pub recursive: Vec<bool>,
    /// For each rule, how many positions in the schema refer to it. A1.
    pub refs: Vec<u32>,
    /// For each node, the CBOR major types a matching item may have. A2.
    pub major: Vec<MajorSet>,
    /// For each node, the refined discriminator. A3.
    pub first: Vec<FirstSet>,
    /// For each group, whether it can match the empty sequence. A4.
    pub nullable: Vec<bool>,
    /// For each node, whether no data item can match it. A4.
    pub unsatisfiable: Vec<bool>,
    /// For each node, whether its decoded form holds a reference into the
    /// input. A5.
    ///
    /// Kept per node as well as per rule because O10 plans a *field*, and a
    /// field's type is a node rather than a rule — `{a: tstr, b: int}` has one
    /// borrowing field and one that is not, and the rule-level answer cannot
    /// distinguish them.
    pub borrows: Vec<bool>,
    /// For each rule, the layout of its decoded form. A5.
    pub layout: Vec<Layout>,
    /// For each node, the cost of its subtree. A6.
    pub size: Vec<SizeHint>,
}

impl Facts {
    /// Whether any analysis has populated these facts.
    pub fn is_computed(&self) -> bool {
        !self.scc_of.is_empty()
    }

    /// Whether `rule` participates in recursion, conservatively `true` when no
    /// analysis has run.
    ///
    /// The conservative default matters: a caller asking "may I inline this?"
    /// must be told "assume not" rather than "no recursion known", because the
    /// second answer turns a missing analysis into an infinite expansion.
    pub fn is_recursive(&self, rule: RuleId) -> bool {
        match self.recursive.get(rule.0 as usize) {
            Some(&r) => r,
            None => true,
        }
    }

    /// The component index of `rule`, if A1 has run.
    pub fn component_of(&self, rule: RuleId) -> Option<usize> {
        self.scc_of
            .get(rule.0 as usize)
            .copied()
            .filter(|&i| i != usize::MAX)
    }

    /// How many positions refer to `rule`, or `u32::MAX` if A1 has not run.
    ///
    /// The default is the one that makes a missing analysis suppress inlining
    /// rather than license it.
    pub fn ref_count(&self, rule: RuleId) -> u32 {
        self.refs.get(rule.0 as usize).copied().unwrap_or(u32::MAX)
    }

    /// The major types `node` may match, or [`MajorSet::ALL`] if A2 has not
    /// run.
    pub fn major_of(&self, node: NodeId) -> MajorSet {
        self.major
            .get(node.0 as usize)
            .copied()
            .unwrap_or(MajorSet::ALL)
    }

    /// The first set of `node`, or [`FirstSet::Any`] if A3 has not run.
    pub fn first_of(&self, node: NodeId) -> &FirstSet {
        self.first.get(node.0 as usize).unwrap_or(&FirstSet::Any)
    }

    /// Whether `group` can match the empty sequence, conservatively `true` if
    /// A4 has not run.
    ///
    /// `true` is the answer that stops a caller concluding a group must consume
    /// something, which is the conclusion that would let it prune a branch that
    /// can in fact be taken.
    pub fn is_nullable(&self, group: GroupId) -> bool {
        match self.nullable.get(group.0 as usize) {
            Some(&n) => n,
            None => true,
        }
    }

    /// Whether `node` provably matches nothing, conservatively `false` if A4
    /// has not run.
    pub fn is_unsatisfiable(&self, node: NodeId) -> bool {
        self.unsatisfiable
            .get(node.0 as usize)
            .copied()
            .unwrap_or(false)
    }

    /// Whether `node`'s decoded form borrows from the input, conservatively
    /// `true` if A5 has not run.
    ///
    /// `true` is the safe default for the same reason [`Layout::UNKNOWN`]
    /// borrows: an unused lifetime parameter is a warning, and a missing one is
    /// a compile error in generated code.
    pub fn node_borrows(&self, node: NodeId) -> bool {
        match self.borrows.get(node.0 as usize) {
            Some(&b) => b,
            None => true,
        }
    }

    /// The layout of `rule`'s decoded form, or [`Layout::UNKNOWN`] if A5 has
    /// not run.
    pub fn layout_of(&self, rule: RuleId) -> Layout {
        self.layout
            .get(rule.0 as usize)
            .copied()
            .unwrap_or(Layout::UNKNOWN)
    }

    /// The cost of `node`'s subtree, or [`SizeHint::UNKNOWN`] if A6 has not
    /// run.
    pub fn size_of(&self, node: NodeId) -> SizeHint {
        self.size
            .get(node.0 as usize)
            .copied()
            .unwrap_or(SizeHint::UNKNOWN)
    }

    /// Discard all derived facts.
    pub fn invalidate(&mut self) {
        *self = Facts::default();
    }
}

// ─── Field plans (O10) ────────────────────────────────────────────────────────

/// How one group entry's field is represented in a decoded value.
///
/// Optimization O10's output. It is a *plan*, not a fact: two schemas with the
/// same facts can be given different plans by a backend that trades code size
/// against copying, which is why plans live outside [`Facts`] and outside the
/// serialized schema (`CDDL_IR_DESIGN.md` §7.2.1).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct FieldPlan {
    /// Whether the field is always present, absent-able, or defaulted.
    pub presence: Presence,
    /// Whether the decoded field borrows from the input.
    pub borrows: bool,
    /// How many times the field repeats.
    pub repeat: Repeat,
}

/// Whether a field can be absent, and what stands in for it.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Presence {
    /// Always present: the field is `T`.
    Always,
    /// May be absent with no stand-in: the field is `Option<T>`.
    Optional,
    /// May be absent, and RFC 8610 §3.8.6 supplies the value when it is: the
    /// field is `T`, initialized to the default.
    ///
    /// Folding the default into the field rather than wrapping it is the point
    /// of the pass. It also removes an `Option` the encoder would have to
    /// unwrap, and §3.8.6's implied `.ne` means the default value is the one
    /// value the field can never hold when present — so the two readings cannot
    /// be confused at run time.
    Default(LitId),
    /// The field can never be present, because its type matches nothing.
    Never,
}

/// How many times a field repeats.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Repeat {
    /// Exactly once: a plain field.
    Once,
    /// Between `lo` and `hi` times inclusive: a fixed-capacity collection.
    Bounded(u64, u64),
    /// At least `lo` times with no upper bound: a growable collection, or a
    /// streaming callback on a target without an allocator.
    Unbounded(u64),
}

/// Optimization outputs that are keyed by handle rather than stored in the
/// arenas.
///
/// Phase 4 extends this with `Dispatch`, `KeyIndex`, and `SeqPlan`; it exists
/// now so that O10 has somewhere to put its answer that is not the schema.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plans {
    /// For each group choice, a plan per entry, in entry order. Empty for a
    /// choice O10 did not reach.
    pub fields: Vec<Box<[FieldPlan]>>,
}

impl Plans {
    /// The plan for entry `index` of `choice`, if O10 produced one.
    pub fn field(&self, choice: crate::ir::ChoiceId, index: usize) -> Option<&FieldPlan> {
        self.fields.get(choice.0 as usize)?.get(index)
    }
}
