/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Discriminability analysis: how much of a data item a dispatcher must read
//! before it can choose a type-choice arm, and which arms cannot be told apart
//! at all.
//!
//! This is the measurement `CDDL_IR_DESIGN.md` §12 S1 promises to bring to the
//! CBOR working group. S1 asks whether there should be a normative notion of a
//! *discriminable* schema — one whose choices can be matched without
//! backtracking — and the trade-off at its heart is how fine the discriminator
//! should be: "A coarse discriminator (major type alone) is cheap, universally
//! implementable, and rejects useful schemas … A fine discriminator … accepts
//! far more real schemas, at the cost of a more complex normative definition and
//! a higher implementation floor."
//!
//! That is an empirical question, and it is the one this module answers. It does
//! not *decide* anything: it reports, for each candidate discriminator strength,
//! how many real choices that strength can dispatch.
//!
//! # Why this is an analysis and not O5
//!
//! O5 rewrites a choice into a `Dispatch` table, which is a commitment to one
//! reading of S1 baked into the IR and into the serialized form. This module
//! computes the same partition and throws it away. Nothing here changes a
//! schema, a `Facts` field or the serialized format, so the measurement can be
//! taken — and published — before the question is settled, which is the whole
//! point of taking it.
//!
//! # The ladder
//!
//! Six strengths, each a superset of the one before, grouped into three bands by
//! what a streaming decoder must do to evaluate them:
//!
//! | Layer | Band | Needs |
//! |---|---|---|
//! | [`Layer::Major`] | head | the head byte's major type |
//! | [`Layer::Tag`] | head | …and the tag number |
//! | [`Layer::Value`] | head | …and the head's own value: an integer, a string payload, a simple value |
//! | [`Layer::Shape`] | header | …and the container's element count, or its set of member keys — but no member's *value* |
//! | [`Layer::Prefix`] | inner | …and a fixed-position array element |
//! | [`Layer::Key`] | inner | …and the value of a designated map key |
//!
//! The band is the part that matters to a constrained target, and it is why
//! [`Layer::Prefix`] sorts below [`Layer::Key`] even though both read inside a
//! container. A fixed-position array element arrives *before* everything that
//! depends on it, so a streaming decoder reads it, dispatches, and carries on
//! with no buffer. A map key may arrive last, so dispatching on its value means
//! either assuming an encoding order the data model does not guarantee, or
//! buffering the map. Those are materially different implementation floors, and
//! a determination that lumped them together would be choosing against the
//! cheaper one by accident.
//!
//! # Soundness
//!
//! Every test here runs one way, the same way [`FirstSet::is_disjoint`] does:
//! it may fail to show two arms disjoint when they are, and must never claim
//! they are disjoint when they are not. A false "disjoint" would licence a jump
//! table that silently rejects data RFC 8610 accepts. A false "overlapping"
//! costs an ordered scan, which is always correct.
//!
//! `tests/ir_discrim.rs` checks that direction against the interpreter rather
//! than taking it on trust: for every pair of arms this module calls disjoint,
//! no corpus input may match both.

use crate::ir::facts::{FirstSet, MajorSet, head_disjoint};
use crate::ir::node::{Entry, EntryBody, HeadSel, Key, Node, Occur, Origin, RuleBody};
use crate::ir::{GroupId, LitId, NodeId, RuleId, Schema};

// ─── The ladder ───────────────────────────────────────────────────────────────

/// What a dispatcher must read to tell two arms apart.
///
/// Ordered weakest to strongest; see the module documentation for the bands.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// The CBOR major type alone. The coarse discriminator of §12 S1's
    /// trade-off, and the only one a decoder can evaluate from a single byte.
    Major,
    /// Major type, plus the tag number for major type 6.
    Tag,
    /// …plus the head's own value: an integer, an exact string payload, a
    /// simple value. Still no bytes beyond the item's own head and payload.
    Value,
    /// …plus a container's element count or its set of member keys. The decoder
    /// must walk the container's keys, but reads no member's value.
    Shape,
    /// …plus a fixed-position array element.
    Prefix,
    /// …plus the value of a map key designated by the schema.
    Key,
}

/// What a decoder must hold to evaluate a [`Layer`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Band {
    /// The item's own head and payload. No buffering, no lookahead.
    Head,
    /// The container's header and keys, but no member value.
    Header,
    /// A value nested inside the container.
    Inner,
}

impl Layer {
    /// The ladder, weakest first.
    pub const LADDER: &'static [Layer] = &[
        Layer::Major,
        Layer::Tag,
        Layer::Value,
        Layer::Shape,
        Layer::Prefix,
        Layer::Key,
    ];

    /// A short name, stable enough to appear in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Major => "major",
            Layer::Tag => "tag",
            Layer::Value => "value",
            Layer::Shape => "shape",
            Layer::Prefix => "prefix",
            Layer::Key => "key",
        }
    }

    /// Which band this layer falls in.
    pub fn band(self) -> Band {
        match self {
            Layer::Major | Layer::Tag | Layer::Value => Band::Head,
            Layer::Shape => Band::Header,
            Layer::Prefix | Layer::Key => Band::Inner,
        }
    }
}

impl Band {
    /// A short name, stable enough to appear in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            Band::Head => "head",
            Band::Header => "header",
            Band::Inner => "inner",
        }
    }
}

// ─── Findings ─────────────────────────────────────────────────────────────────

/// Why two arms could not be told apart, even at [`Layer::Key`].
///
/// Diagnostic only: a reason is what a user is told when determinization falls
/// back to an ordered scan, so it has to name the obstacle rather than restate
/// the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// An arm admits any data item at all, so nothing can be excluded.
    AnyArm,
    /// Both arms are maps, and no member key is required by one and refused by
    /// the other, no element count separates them, and no shared required key
    /// has disjoint value types.
    Maps,
    /// Both arms are arrays, with overlapping lengths and no fixed position at
    /// which their elements differ.
    Arrays,
    /// Both arms are tagged, and at least one tag number is an RFC 9682
    /// head-number expression that cannot be enumerated statically
    /// (`CDDL_IR_DESIGN.md` §12 S5).
    DynamicTag,
    /// Both arms are strings of the same major type, and at least one admits
    /// payloads it does not enumerate.
    OpenPayload,
    /// Both arms reach the same major types and the lattice has nothing finer
    /// to say about them.
    SameMajor(MajorSet),
    /// An arm's reference chain does not resolve, so there is nothing to
    /// compare. A broken schema, reported by `Schema::validate` in its own
    /// right.
    Unresolved,
}

impl Reason {
    /// A short name, stable enough to appear in a report.
    pub fn as_str(&self) -> &'static str {
        match self {
            Reason::AnyArm => "any-arm",
            Reason::Maps => "maps",
            Reason::Arrays => "arrays",
            Reason::DynamicTag => "dynamic-tag",
            Reason::OpenPayload => "open-payload",
            Reason::SameMajor(_) => "same-major",
            Reason::Unresolved => "unresolved",
        }
    }
}

/// Two arms of one choice that cannot be told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    /// Index of the earlier arm, into the choice's `arms`.
    pub a: usize,
    /// Index of the later arm.
    pub b: usize,
    /// What stopped the analysis separating them.
    pub reason: Reason,
}

/// One type choice, and what it would take to dispatch it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The [`Node::Choice`] itself.
    pub choice: NodeId,
    /// The rule the walk reached it from — for naming it in a report. A node
    /// reachable from several rules is attributed to the first one walked.
    pub rule: RuleId,
    /// How many arms it has.
    pub arms: usize,
    /// The weakest layer at which *every* pair of arms is disjoint, or `None`
    /// if some pair is not disjoint even at [`Layer::Key`].
    pub layer: Option<Layer>,
    /// The pairs that are not disjoint. Empty exactly when `layer` is `Some`.
    pub overlaps: Vec<Overlap>,
    /// Whether some arm is itself a choice. O2 flattens these, so a site with
    /// this set is a site whose measurement is weaker than it looks: a nested
    /// arm has no container to inspect, so only its first set is available.
    pub nested: bool,
}

/// The discriminability of one schema.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Every reachable type choice with two or more arms.
    pub sites: Vec<Site>,
    /// Reachable groups with more than one `//` alternative.
    ///
    /// Counted and not analysed. A group choice is an ordered choice under the
    /// same PEG semantics, but dispatching one means dispatching on a *key set*
    /// inside a map or a position inside an array, which is O6 and O7's
    /// business and is governed by S2 and S3 rather than S1. Reporting the
    /// count keeps the measurement's scope honest.
    pub group_choices: usize,
    /// Whether A2/A3 had been run. With no facts every first set reads as
    /// [`FirstSet::Any`], so a report taken on an un-analysed schema is
    /// vacuous rather than wrong.
    pub facts_computed: bool,
}

impl Report {
    /// Sites with a layer at which they dispatch.
    pub fn discriminable(&self) -> usize {
        self.sites.iter().filter(|s| s.layer.is_some()).count()
    }

    /// How many sites have each layer as their weakest sufficient one.
    pub fn by_layer(&self) -> [usize; 6] {
        let mut out = [0usize; 6];
        for site in &self.sites {
            if let Some(layer) = site.layer {
                out[layer as usize] += 1;
            }
        }
        out
    }

    /// How many sites dispatch within `band` or cheaper.
    pub fn within_band(&self, band: Band) -> usize {
        self.sites
            .iter()
            .filter(|s| s.layer.is_some_and(|l| l.band() <= band))
            .count()
    }

    /// The weakest layer at which the *whole schema* dispatches, or `None` if
    /// any site has none.
    ///
    /// This is the schema-level verdict a normative profile would turn on: a
    /// schema is in a "CDDL-D at layer L" profile iff this is `Some(l)` with
    /// `l <= L`.
    pub fn schema_layer(&self) -> Option<Layer> {
        let mut worst = Layer::Major;
        for site in &self.sites {
            worst = worst.max(site.layer?);
        }
        Some(worst)
    }
}

// ─── Entry point ──────────────────────────────────────────────────────────────

/// Analyse every reachable type choice in `schema`.
///
/// Requires `ir::analyse` to have run; see [`Report::facts_computed`].
pub fn discriminability(schema: &Schema) -> Report {
    let mut report = Report {
        facts_computed: schema.facts().is_computed(),
        ..Report::default()
    };

    let mut seen_nodes = vec![false; schema.node_count()];
    let mut seen_groups = vec![false; schema.group_count()];

    // Only document rules are seeds.
    //
    // Pass L6 lowers the whole RFC 8610 prelude into every schema, choices and
    // all, so seeding from prelude rules would report the same nine prelude
    // sites for every schema in a corpus and bury the document's own. Prelude
    // choices are not *excluded*: a `Node::Ref` to one is followed like any
    // other, so `a = number` does report `int / float`, attributed to `a`. The
    // rule is simply that a choice counts when the document can reach it, which
    // is also the only condition under which a generator would emit code for
    // it.
    //
    // Templates are walked only through their instantiations, which pass L4 has
    // already created as ordinary rules; a template body still holds
    // `Node::Param`, whose first set is meaningless.
    for (id, rule) in schema.rules() {
        if rule.is_template() || matches!(rule.origin, Origin::Prelude) {
            continue;
        }
        let mut nodes: Vec<NodeId> = Vec::new();
        let mut groups: Vec<GroupId> = Vec::new();
        match &rule.body {
            RuleBody::Type(n) => nodes.push(*n),
            RuleBody::Group(g) => groups.push(*g),
        }
        walk(
            schema,
            id,
            &mut nodes,
            &mut groups,
            &mut seen_nodes,
            &mut seen_groups,
            &mut report,
        );
    }

    report
}

/// Drain the two worklists, recording sites as they are reached.
fn walk(
    schema: &Schema,
    owner: RuleId,
    nodes: &mut Vec<NodeId>,
    groups: &mut Vec<GroupId>,
    seen_nodes: &mut [bool],
    seen_groups: &mut [bool],
    report: &mut Report,
) {
    while !nodes.is_empty() || !groups.is_empty() {
        while let Some(id) = nodes.pop() {
            let Some(slot) = seen_nodes.get_mut(id.0 as usize) else {
                continue;
            };
            if *slot {
                continue;
            }
            *slot = true;
            let Some(node) = schema.node(id) else {
                continue;
            };
            match node {
                Node::Choice { arms } => {
                    if arms.len() >= 2 {
                        report.sites.push(analyse_choice(schema, owner, id, arms));
                    }
                    nodes.extend(arms.iter().copied());
                }
                Node::Range { lo, hi, .. } => {
                    nodes.push(*lo);
                    nodes.push(*hi);
                }
                Node::Tag { inner, number } => {
                    nodes.push(*inner);
                    if let HeadSel::Dynamic(n) = number {
                        nodes.push(*n);
                    }
                }
                Node::Map(g) | Node::Array(g) | Node::Enum(g) => groups.push(*g),
                Node::Control {
                    target, controller, ..
                } => {
                    nodes.push(*target);
                    nodes.push(*controller);
                }
                Node::Ref(rule) => {
                    if let Some(def) = schema.rule(*rule) {
                        match &def.body {
                            RuleBody::Type(n) => nodes.push(*n),
                            RuleBody::Group(g) => groups.push(*g),
                        }
                    }
                }
                Node::Unwrap { args, .. } | Node::Inst { args, .. } => {
                    nodes.extend(args.iter().copied());
                }
                Node::Any | Node::Major { .. } | Node::Lit(_) | Node::Param(_) => {}
                Node::Unresolved(_) => {}
            }
        }

        while let Some(id) = groups.pop() {
            let Some(slot) = seen_groups.get_mut(id.0 as usize) else {
                continue;
            };
            if *slot {
                continue;
            }
            *slot = true;
            let Some(group) = schema.group(id) else {
                continue;
            };
            if group.choices.len() > 1 {
                report.group_choices += 1;
            }
            for &choice in group.choices.iter() {
                let Some(gc) = schema.choice(choice) else {
                    continue;
                };
                for entry in gc.entries.iter() {
                    match &entry.key {
                        Key::Type(n) => nodes.push(*n),
                        Key::Lit(_) | Key::None => {}
                    }
                    match &entry.body {
                        EntryBody::Value(n) => nodes.push(*n),
                        EntryBody::Group(g) => groups.push(*g),
                        EntryBody::Include { args, .. } => {
                            nodes.extend(args.iter().copied());
                        }
                    }
                }
            }
        }
    }
}

/// Find the weakest layer that separates every pair of `arms`.
fn analyse_choice(schema: &Schema, owner: RuleId, choice: NodeId, arms: &[NodeId]) -> Site {
    let info: Vec<ArmInfo> = arms.iter().map(|&a| ArmInfo::of(schema, a)).collect();
    let nested = info.iter().any(|a| a.is_choice);

    let mut layer = None;
    for &candidate in Layer::LADDER {
        if all_pairs_disjoint(schema, &info, candidate) {
            layer = Some(candidate);
            break;
        }
    }

    let mut overlaps = Vec::new();
    if layer.is_none() {
        for i in 0..info.len() {
            for j in (i + 1)..info.len() {
                if !disjoint_arms(schema, &info[i], &info[j], Layer::Key) {
                    overlaps.push(Overlap {
                        a: i,
                        b: j,
                        reason: reason_for(&info[i], &info[j]),
                    });
                }
            }
        }
    }

    Site {
        choice,
        rule: owner,
        arms: arms.len(),
        layer,
        overlaps,
        nested,
    }
}

fn all_pairs_disjoint(schema: &Schema, info: &[ArmInfo], layer: Layer) -> bool {
    for i in 0..info.len() {
        for j in (i + 1)..info.len() {
            if !disjoint_arms(schema, &info[i], &info[j], layer) {
                return false;
            }
        }
    }
    true
}

/// Whether two types can be told apart by reading no more than `layer` allows.
///
/// Public so that the soundness gate can drive it directly over arbitrary node
/// pairs rather than only over the pairs a schema happens to put in a choice.
pub fn disjoint_at(schema: &Schema, a: NodeId, b: NodeId, layer: Layer) -> bool {
    disjoint_arms(
        schema,
        &ArmInfo::of(schema, a),
        &ArmInfo::of(schema, b),
        layer,
    )
}

// ─── Per-arm description ──────────────────────────────────────────────────────

/// What the layers need to know about one arm.
struct ArmInfo<'s> {
    first: &'s FirstSet,
    /// `None` when the arm is not a container, or does not resolve.
    container: Option<Container>,
    is_choice: bool,
    resolved: bool,
}

/// Whether a container is a map or an array. The two differ only in which
/// layers can say anything about them, so they share one description.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Form {
    Map,
    Array,
}

struct Container {
    form: Form,
    /// One per `//` alternative. An arm matches if *any* alternative does, so
    /// every test here quantifies over all pairs of alternatives.
    alts: Vec<Alt>,
}

/// One `//` alternative of a container.
struct Alt {
    /// Lower bound on the number of data items the alternative admits — map
    /// entries, or array elements.
    min: u64,
    /// Upper bound, or `None` if unbounded.
    max: Option<u64>,
    /// Literal member keys that must be present, each with the value type it
    /// carries where there is a single one.
    required: Vec<(LitId, Option<NodeId>)>,
    /// Literal member keys that may be present, required ones included.
    possible: Vec<LitId>,
    /// Whether a member key outside `possible` can appear — a type-valued key,
    /// an unexpanded sub-group, anything the walk could not enumerate.
    open: bool,
    /// Leading array elements at fixed positions: entries that occur exactly
    /// once, carry no key, and hold a single value type. Truncated at the first
    /// entry that does not.
    prefix: Vec<NodeId>,
}

/// Cap on how deep sub-group inlining goes. A group nested deeper than this
/// leaves its entry unexpanded, which every consumer reads conservatively.
const MAX_SHAPE_DEPTH: usize = 12;

/// Cap on the alternatives one container is described by. A cross product
/// larger than this leaves the sub-group entry unexpanded instead.
const MAX_ALTS: usize = 16;

impl<'s> ArmInfo<'s> {
    fn of(schema: &'s Schema, arm: NodeId) -> Self {
        let first = schema.facts().first_of(arm);
        let Some((_, node)) = schema.resolve(arm) else {
            return ArmInfo {
                first,
                container: None,
                is_choice: false,
                resolved: false,
            };
        };
        let container = match node {
            Node::Map(g) => Some(Container {
                form: Form::Map,
                alts: alternatives(schema, *g, 0)
                    .into_iter()
                    .map(|entries| describe(schema, &entries, Form::Map))
                    .collect(),
            }),
            Node::Array(g) => Some(Container {
                form: Form::Array,
                alts: alternatives(schema, *g, 0)
                    .into_iter()
                    .map(|entries| describe(schema, &entries, Form::Array))
                    .collect(),
            }),
            _ => None,
        };
        ArmInfo {
            first,
            container,
            is_choice: matches!(node, Node::Choice { .. }),
            resolved: true,
        }
    }
}

/// A container's `//` alternatives, with exactly-once sub-groups inlined.
///
/// Inlining is what lets a schema written as `{ common, ( a: int // b: int ) }`
/// be described by two alternatives rather than by one alternative holding an
/// opaque entry. It is bounded twice over — by depth and by the number of
/// alternatives — and both bounds degrade into "leave the entry alone", which
/// is read conservatively everywhere.
fn alternatives(schema: &Schema, group: GroupId, depth: usize) -> Vec<Vec<Entry>> {
    let Some(g) = schema.group(group) else {
        return Vec::new();
    };
    let mut out: Vec<Vec<Entry>> = Vec::new();
    for &choice in g.choices.iter() {
        let Some(gc) = schema.choice(choice) else {
            continue;
        };
        let mut acc: Vec<Vec<Entry>> = vec![Vec::new()];
        for entry in gc.entries.iter() {
            let expand = match &entry.body {
                EntryBody::Group(sub)
                    if entry.occur == Occur::EXACTLY_ONCE
                        && entry.key == Key::None
                        && depth < MAX_SHAPE_DEPTH =>
                {
                    let subs = alternatives(schema, *sub, depth + 1);
                    if !subs.is_empty() && subs.len().saturating_mul(acc.len()) <= MAX_ALTS {
                        Some(subs)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            match expand {
                Some(subs) => {
                    let mut next = Vec::with_capacity(acc.len() * subs.len());
                    for base in &acc {
                        for sub in &subs {
                            let mut row = base.clone();
                            row.extend(sub.iter().cloned());
                            next.push(row);
                        }
                    }
                    acc = next;
                }
                None => {
                    for row in &mut acc {
                        row.push(entry.clone());
                    }
                }
            }
        }
        out.extend(acc);
        if out.len() > MAX_ALTS {
            out.truncate(MAX_ALTS);
            break;
        }
    }
    out
}

/// Describe one alternative.
fn describe(schema: &Schema, entries: &[Entry], form: Form) -> Alt {
    let mut alt = Alt {
        min: 0,
        max: Some(0),
        required: Vec::new(),
        possible: Vec::new(),
        open: false,
        prefix: Vec::new(),
    };
    let mut prefix_open = true;

    for entry in entries {
        let (imin, imax) = item_count(schema, entry, 0);
        alt.min = alt.min.saturating_add(entry.occur.lo.saturating_mul(imin));
        alt.max = match (alt.max, entry.occur.hi, imax) {
            (Some(acc), Some(hi), Some(per)) => Some(acc.saturating_add(hi.saturating_mul(per))),
            _ => None,
        };

        if form == Form::Map {
            match (&entry.key, &entry.body) {
                (Key::Lit(k), body) => {
                    alt.possible.push(*k);
                    if entry.occur.lo >= 1 {
                        let value = match body {
                            EntryBody::Value(n) => Some(*n),
                            _ => None,
                        };
                        alt.required.push((*k, value));
                    }
                }
                (Key::Type(k), body) => match key_literals(schema, *k, 0) {
                    // A key type that admits exactly one literal *is* a literal
                    // key. This is not a corner case: real CDDL writes a map
                    // discriminant as `&(eat_profile: 265)` far more often than
                    // as a bare `265`, because the enumeration is how you give
                    // the number a name. Treating the two differently would
                    // make this measurement a fact about an idiom rather than
                    // about the schema.
                    Some(lits) if lits.len() == 1 => {
                        alt.possible.push(lits[0]);
                        if entry.occur.lo >= 1 {
                            let value = match body {
                                EntryBody::Value(n) => Some(*n),
                                _ => None,
                            };
                            alt.required.push((lits[0], value));
                        }
                    }
                    // Several literals and nothing else. The key set is still
                    // fully enumerated, which is all a presence test needs.
                    // Nothing is *required*, because such an entry requires one
                    // of the literals rather than all of them.
                    Some(lits) => alt.possible.extend(lits),
                    // Anything else admits payloads this walk cannot enumerate.
                    None => alt.open = true,
                },
                // A keyless entry in a map is either a sub-group whose keys
                // were not inlined, or a malformed map. Both are opaque.
                (Key::None, _) => alt.open = true,
            }
        }

        if form == Form::Array && prefix_open {
            match (&entry.key, &entry.body, entry.occur) {
                (Key::None, EntryBody::Value(n), Occur::EXACTLY_ONCE) => alt.prefix.push(*n),
                _ => prefix_open = false,
            }
        }
    }

    alt.possible.sort_unstable();
    alt.possible.dedup();
    alt.required.sort_unstable_by_key(|(k, _)| *k);
    alt
}

/// The exact, finite set of literals a map key type admits, or `None` if it
/// admits anything a literal set cannot describe.
///
/// `None` is the conservative answer and costs only precision: the caller marks
/// the alternative `open`, and an open alternative is never used to prove a key
/// absent.
fn key_literals(schema: &Schema, key: NodeId, depth: usize) -> Option<Vec<LitId>> {
    if depth > MAX_SHAPE_DEPTH {
        return None;
    }
    match schema.node(key)? {
        Node::Lit(l) => Some(vec![*l]),
        Node::Ref(rule) => match schema.rule(*rule)?.body {
            RuleBody::Type(n) => key_literals(schema, n, depth + 1),
            RuleBody::Group(_) => None,
        },
        Node::Choice { arms } => {
            let mut out = Vec::new();
            for &arm in arms.iter() {
                out.extend(key_literals(schema, arm, depth + 1)?);
            }
            Some(out)
        }
        // `&(a: 1, b: 2)` enumerates the values 1 and 2; the names are labels
        // (RFC 8610 §2.2.3), so it is the entry *bodies* that are admissible
        // keys, not the entry keys.
        Node::Enum(g) => {
            let group = schema.group(*g)?;
            let mut out = Vec::new();
            for &choice in group.choices.iter() {
                let gc = schema.choice(choice)?;
                for entry in gc.entries.iter() {
                    match &entry.body {
                        EntryBody::Value(n) => out.extend(key_literals(schema, *n, depth + 1)?),
                        _ => return None,
                    }
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// How many data items one repetition of `entry` contributes.
fn item_count(schema: &Schema, entry: &Entry, depth: usize) -> (u64, Option<u64>) {
    match &entry.body {
        EntryBody::Value(_) => (1, Some(1)),
        EntryBody::Group(g) if depth < MAX_SHAPE_DEPTH => {
            let Some(group) = schema.group(*g) else {
                return (0, None);
            };
            let mut lo: Option<u64> = None;
            let mut hi: Option<u64> = Some(0);
            for &choice in group.choices.iter() {
                let Some(gc) = schema.choice(choice) else {
                    continue;
                };
                let mut cmin = 0u64;
                let mut cmax = Some(0u64);
                for e in gc.entries.iter() {
                    let (imin, imax) = item_count(schema, e, depth + 1);
                    cmin = cmin.saturating_add(e.occur.lo.saturating_mul(imin));
                    cmax = match (cmax, e.occur.hi, imax) {
                        (Some(acc), Some(h), Some(per)) => {
                            Some(acc.saturating_add(h.saturating_mul(per)))
                        }
                        _ => None,
                    };
                }
                lo = Some(lo.map_or(cmin, |l: u64| l.min(cmin)));
                hi = match (hi, cmax) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    _ => None,
                };
            }
            // No choices at all matches nothing; an empty interval would make
            // every arity test succeed, so report the widest instead.
            (lo.unwrap_or(0), if lo.is_none() { None } else { hi })
        }
        // An unexpanded sub-group or an unresolved include: no bound is known.
        _ => (0, None),
    }
}

// ─── The layer tests ──────────────────────────────────────────────────────────

fn disjoint_arms(schema: &Schema, a: &ArmInfo<'_>, b: &ArmInfo<'_>, layer: Layer) -> bool {
    if !a.resolved || !b.resolved {
        return false;
    }

    // Layers 1-3 are the `FirstSet` lattice, projected down to the strength
    // being asked about.
    if a.first.majors().is_disjoint(b.first.majors()) {
        return true;
    }
    if layer == Layer::Major {
        return false;
    }
    if tag_disjoint(a.first, b.first) {
        return true;
    }
    if layer == Layer::Tag {
        return false;
    }
    if a.first.is_disjoint(b.first) {
        return true;
    }
    if layer == Layer::Value {
        return false;
    }

    // Layers 4-6 need both arms to be containers of the same kind. Different
    // kinds were already separated on major type.
    let (Some(ca), Some(cb)) = (&a.container, &b.container) else {
        return false;
    };
    if ca.form != cb.form || ca.alts.is_empty() || cb.alts.is_empty() {
        return false;
    }

    // An arm matches if any of its alternatives does, so the arms are disjoint
    // only when every pairing of alternatives is.
    ca.alts.iter().all(|x| {
        cb.alts
            .iter()
            .all(|y| alts_disjoint(schema, ca.form, x, y, layer))
    })
}

fn alts_disjoint(schema: &Schema, form: Form, a: &Alt, b: &Alt, layer: Layer) -> bool {
    // Shape: the element count, and for maps the set of required keys.
    if counts_disjoint(a, b) {
        return true;
    }
    if form == Form::Map && key_presence_disjoint(a, b) {
        return true;
    }
    if layer == Layer::Shape {
        return false;
    }

    if form == Form::Array && prefix_disjoint(schema, a, b) {
        return true;
    }
    if layer == Layer::Prefix {
        return false;
    }

    form == Form::Map && key_value_disjoint(schema, a, b)
}

/// Whether two tagged types are separated by their tag numbers alone.
///
/// Deliberately narrower than [`FirstSet::is_disjoint`] on the same pair, which
/// also recurses into the tagged types. Recursing is layer 3's business; this
/// is layer 2.
fn tag_disjoint(a: &FirstSet, b: &FirstSet) -> bool {
    match (a, b) {
        (FirstSet::Tags { sel: x, .. }, FirstSet::Tags { sel: y, .. }) => head_disjoint(x, y),
        _ => false,
    }
}

/// Whether no data item satisfies both element-count intervals.
fn counts_disjoint(a: &Alt, b: &Alt) -> bool {
    let above = |x: &Alt, y: &Alt| y.max.is_some_and(|hi| x.min > hi);
    above(a, b) || above(b, a)
}

/// Whether some member key is required by one alternative and refused by the
/// other.
///
/// Sound because a CDDL map is exact: RFC 8610 Appendix C matches a map only
/// when its entries can be ordered to match the group, so an entry whose key no
/// group entry admits is a mismatch, not a tolerated extra. A key required by
/// `a` and outside `b`'s enumerable keys therefore separates them — provided
/// `b` is not open, since an open alternative admits keys this walk never saw.
fn key_presence_disjoint(a: &Alt, b: &Alt) -> bool {
    let excludes = |x: &Alt, y: &Alt| {
        !y.open
            && x.required
                .iter()
                .any(|(k, _)| y.possible.binary_search(k).is_err())
    };
    excludes(a, b) || excludes(b, a)
}

/// Whether some array position holds disjoint element types in both.
fn prefix_disjoint(schema: &Schema, a: &Alt, b: &Alt) -> bool {
    let facts = schema.facts();
    a.prefix
        .iter()
        .zip(b.prefix.iter())
        .any(|(&x, &y)| facts.first_of(x).is_disjoint(facts.first_of(y)))
}

/// Whether some key required by both carries disjoint value types.
///
/// This is §12 S1's "designated key" discriminator, and the shape it finds is
/// the common one: `{ type: "a", … } // { type: "b", … }`.
fn key_value_disjoint(schema: &Schema, a: &Alt, b: &Alt) -> bool {
    let facts = schema.facts();
    for (key, va) in &a.required {
        let Some(va) = va else { continue };
        for (other, vb) in &b.required {
            if other != key {
                continue;
            }
            let Some(vb) = vb else { continue };
            if facts.first_of(*va).is_disjoint(facts.first_of(*vb)) {
                return true;
            }
        }
    }
    false
}

/// Name the obstacle for a pair the strongest layer could not separate.
fn reason_for(a: &ArmInfo<'_>, b: &ArmInfo<'_>) -> Reason {
    if !a.resolved || !b.resolved {
        return Reason::Unresolved;
    }
    if matches!(a.first, FirstSet::Any) || matches!(b.first, FirstSet::Any) {
        return Reason::AnyArm;
    }
    match (&a.container, &b.container) {
        (Some(x), Some(y)) if x.form == y.form => {
            return match x.form {
                Form::Map => Reason::Maps,
                Form::Array => Reason::Arrays,
            };
        }
        _ => {}
    }
    match (a.first, b.first) {
        (FirstSet::Tags { sel: x, .. }, FirstSet::Tags { sel: y, .. })
            if !x.is_static() || !y.is_static() =>
        {
            Reason::DynamicTag
        }
        (
            FirstSet::Texts { open: ao, .. } | FirstSet::Bytes { open: ao, .. },
            FirstSet::Texts { open: bo, .. } | FirstSet::Bytes { open: bo, .. },
        ) if *ao || *bo => Reason::OpenPayload,
        _ => Reason::SameMajor(a.first.majors().intersect(b.first.majors())),
    }
}

// ─── Rendering ────────────────────────────────────────────────────────────────

/// A one-line summary of a report, for a measurement harness.
pub fn summary(report: &Report) -> String {
    let by = report.by_layer();
    let mut out = String::new();
    out.push_str("sites=");
    push_num(&mut out, report.sites.len() as u64);
    out.push_str(" discriminable=");
    push_num(&mut out, report.discriminable() as u64);
    for (i, &layer) in Layer::LADDER.iter().enumerate() {
        out.push(' ');
        out.push_str(layer.as_str());
        out.push('=');
        push_num(&mut out, by[i] as u64);
    }
    out.push_str(" group-choices=");
    push_num(&mut out, report.group_choices as u64);
    out
}

/// The name of the rule a site was reached from, with the choice's arm count.
///
/// Separate from [`Site`] so that the analysis holds handles rather than
/// strings — a report over 650 schemas allocates enough as it is.
pub fn site_label(schema: &Schema, site: &Site) -> String {
    let mut out = match schema.rule(site.rule) {
        Some(def) => schema.name(def.name).to_owned(),
        None => String::from("<unknown>"),
    };
    out.push_str(" (");
    push_num(&mut out, site.arms as u64);
    out.push_str(" arms)");
    out
}

fn push_num(out: &mut String, mut n: u64) {
    if n == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out.push_str(core::str::from_utf8(&buf[i..]).unwrap_or("?"));
}
