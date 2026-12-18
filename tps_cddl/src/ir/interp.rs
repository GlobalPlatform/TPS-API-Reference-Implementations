/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! A reference CBOR matcher over the resolved IR.
//!
//! This is the IR's *equivalence oracle*, not its fast path. Its job is to be
//! visibly a transliteration of RFC 8610 Appendix C, so that the optimizer and
//! the generated decoders can be checked against something whose correctness
//! is arguable from the standard rather than from this crate's history. Where
//! Appendix C states a matching rule as an existential, this module searches;
//! where a generated matcher will later use an index to get the same answer
//! faster, that is an optimization to be justified against *this*.
//!
//! # Two engines, because the open questions are about algorithms
//!
//! [`MatchPolicy`] selects between readings that RFC 8610 does not settle, so
//! the alternatives can be *measured* rather than argued about — see
//! `CDDL_IR_DESIGN.md` §12 S2 (map search and cut propagation) and S3
//! (occurrence expansion order). The two readings of an occurrence indicator
//! are different enough that one engine cannot express both honestly, so there
//! are two:
//!
//! * [`OccurPolicy::Backtrack`] compiles each group to a small automaton
//!   (`Nfa`) and tracks the whole set of reachable states, which accepts a
//!   sequence exactly when *some* expansion of the occurrence indicators does.
//!   An array feeds its elements through in encounter order; a map searches for
//!   an order that works, pruned by that same state set — which is what makes
//!   transliterating Appendix C's existential tractable instead of factorial
//!   in practice.
//!
//! * [`OccurPolicy::Committed`] walks the entries in order and takes the
//!   longest run of each repeated group without ever reconsidering, which is
//!   what a single-pass decoder does and therefore what the code generator
//!   will want to emit.
//!
//! The defaults are the readings this crate considers best supported by the
//! text; `tests/ir_differential.rs` reports how often the others disagree.
//!
//! # Honest about what it cannot decide
//!
//! A verdict carries [`Caveat`]s. Several CDDL constructs cannot be decided
//! here — `.regexp` needs a regular-expression engine, `.abnf` needs an ABNF
//! one, `.plus`/`.cat`/`.det` need the constant folding of optimization O1 —
//! and an unknown control operator must be *representable* (RFC 9165 §5 makes
//! the operator set an IANA registry) without being enforceable. Rather than
//! silently accepting those as unconstrained and reporting a clean verdict,
//! this module accepts them and says so, so a differential test can exclude
//! exactly the inputs whose verdict it did not really compute.

use std::collections::BTreeSet;
use std::fmt;

use tps_minicbor::{Decoder, Float, Item};

use crate::ir::Schema;
use crate::ir::node::{
    ChoiceId, CmpOp, CtlOp, Entry, EntryBody, GroupId, HeadSel, Key, Lit, LitId, Node, NodeId,
    Occur, RuleBody, RuleId,
};

// ─── Policy ───────────────────────────────────────────────────────────────────

/// How to match a map against a group, where RFC 8610 leaves room.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum MapPolicy {
    /// Look for an order of the map's pairs that matches the group.
    ///
    /// This is Appendix C's own wording — a map matches when its pairs "can be
    /// ordered in such a way that the resulting sequence matches the group
    /// expression" — so it is the default. The open question (S2) is not
    /// whether this is a search but how `cut` constrains it.
    Search,
    /// Take the pairs in the order the encoder wrote them.
    ///
    /// Cheap, implementable by a one-pass decoder, and what a hand-written
    /// parser naturally does. It rejects maps that [`MapPolicy::Search`]
    /// accepts, so selecting it narrows the language — the point of having it
    /// is to measure by how much on real schemas.
    Greedy,
}

/// How to try the repetition counts an occurrence indicator admits.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum OccurPolicy {
    /// Treat the implied group choice as one a failed continuation may
    /// reconsider.
    ///
    /// Appendix C says an occurrence indicator "acts as a (possibly infinite)
    /// group choice", and that group choices have PEG semantics — but PEG's
    /// first-match-wins only determines an outcome once the *order* of the
    /// alternatives is fixed, and that order is exactly what the text does not
    /// state (S3). Reconsidering is the one reading that does not depend on
    /// the missing order: it accepts a data item precisely when *some* order
    /// of the alternatives would, so it is the union of every committed
    /// reading. That makes it both the safest default and the natural thing to
    /// recommend if the WG wants order-independence.
    Backtrack,
    /// Take the longest run of each repeated group and never retry a shorter
    /// one.
    ///
    /// True PEG with the alternatives ordered longest-first. Strictly narrower
    /// than [`OccurPolicy::Backtrack`]: `[* int, int]` matches `[1, 2]` under
    /// reconsideration and not under commitment, because `* int` takes both
    /// elements and the trailing `int` then has nothing left.
    Committed,
}

/// The readings of RFC 8610 to use where it admits more than one.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct MatchPolicy {
    /// How maps are matched.
    pub map: MapPolicy,
    /// How occurrence indicators are expanded.
    pub occur: OccurPolicy,
}

impl MatchPolicy {
    /// The reading this crate considers best supported by RFC 8610.
    pub const RFC: MatchPolicy = MatchPolicy {
        map: MapPolicy::Search,
        occur: OccurPolicy::Backtrack,
    };

    /// The reading a single-pass decoder can implement without buffering or
    /// backtracking.
    ///
    /// Not a conformance claim — a *measurement* target, so the cost of the
    /// restriction can be stated in schemas rather than in opinions.
    pub const ONE_PASS: MatchPolicy = MatchPolicy {
        map: MapPolicy::Greedy,
        occur: OccurPolicy::Committed,
    };

    /// Every combination, so a differential test can vary one axis at a time.
    pub const ALL: [MatchPolicy; 4] = [
        MatchPolicy {
            map: MapPolicy::Search,
            occur: OccurPolicy::Backtrack,
        },
        MatchPolicy {
            map: MapPolicy::Search,
            occur: OccurPolicy::Committed,
        },
        MatchPolicy {
            map: MapPolicy::Greedy,
            occur: OccurPolicy::Backtrack,
        },
        MatchPolicy {
            map: MapPolicy::Greedy,
            occur: OccurPolicy::Committed,
        },
    ];
}

impl Default for MatchPolicy {
    fn default() -> Self {
        Self::RFC
    }
}

// ─── Verdicts ─────────────────────────────────────────────────────────────────

/// A construct the matcher could not decide, and therefore did not enforce.
///
/// Every variant means the same thing operationally: the construct was treated
/// as placing no constraint, so a `matched: true` verdict is an upper bound
/// rather than a decision. Keeping them distinct is what lets a differential
/// test say *why* it skipped an input.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Caveat {
    /// The search budget ran out; the verdict may be wrong in either
    /// direction.
    BudgetExhausted,
    /// A control operator with no implementation here: `.regexp` and `.abnf`
    /// need grammar engines, and an operator from the IANA registry that this
    /// crate does not know must be representable without being enforceable.
    UnsupportedControl(String),
    /// `.plus`, `.cat`, or `.det`: the controller is a computed literal, which
    /// optimization O1 produces and lowering does not.
    ComputedLiteral(String),
    /// A tag or head number given by a type rather than a literal (RFC 9165),
    /// which cannot be enumerated statically. Design question S5.
    DynamicHeadNumber,
    /// `#M.ai` for a major type whose additional information a decoded item
    /// does not carry.
    ///
    /// For major type 7 the additional information *is* the item's identity
    /// and is recoverable; for the others it is the argument's encoding width,
    /// which a decoder has deliberately normalized away. Deciding it would
    /// mean reading the raw head bytes.
    HeadInfoNotRecoverable {
        /// The major type whose additional information was requested.
        major: u8,
    },
    /// Lowering scaffolding reached the matcher, which
    /// `Schema::validate(Strictness::Lowered)` is supposed to rule out.
    Scaffolding(&'static str),
    /// A rule was used in a position its inferred kind does not fit — a group
    /// where a type belongs, or the reverse. Design question S6.
    KindMismatch(&'static str),
    /// An occurrence lower bound exceeding the number of items available,
    /// where whether the repeated group can match nothing — and so whether the
    /// surplus repetitions are free — could not be determined.
    OccurrenceBeyondInput,
}

impl fmt::Display for Caveat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caveat::BudgetExhausted => write!(f, "search budget exhausted"),
            Caveat::UnsupportedControl(op) => write!(f, "control operator `{op}` not implemented"),
            Caveat::ComputedLiteral(op) => {
                write!(f, "control operator `{op}` needs constant folding")
            }
            Caveat::DynamicHeadNumber => write!(f, "head number given by a type, not a literal"),
            Caveat::HeadInfoNotRecoverable { major } => write!(
                f,
                "additional information of major type {major} is not recoverable \
                 from a decoded item"
            ),
            Caveat::Scaffolding(what) => {
                write!(f, "lowering scaffolding reached the matcher: {what}")
            }
            Caveat::KindMismatch(what) => write!(f, "rule used against its inferred kind: {what}"),
            Caveat::OccurrenceBeyondInput => {
                write!(f, "occurrence lower bound exceeds the available items")
            }
        }
    }
}

/// The result of matching a data item against a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the data item matched.
    pub matched: bool,
    /// Constructs that were not enforced, sorted and deduplicated.
    ///
    /// Empty means the verdict is a decision. Non-empty means it is an upper
    /// bound: everything listed was treated as unconstrained.
    pub caveats: Vec<Caveat>,
}

impl Outcome {
    /// Whether the verdict was actually decided rather than assumed.
    pub fn is_exact(&self) -> bool {
        self.caveats.is_empty()
    }
}

/// Why a match could not be attempted at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterpError {
    /// The input is not a single well-formed CBOR data item.
    NotCbor(String),
    /// The schema nominates no entry point (RFC 9682 §3.1 permits this).
    NoRoot,
    /// The requested rule handle does not resolve.
    NoSuchRule(RuleId),
    /// The requested rule is a generic template, which has no instances.
    Template(RuleId),
}

impl fmt::Display for InterpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InterpError::NotCbor(e) => write!(f, "not valid CBOR: {e}"),
            InterpError::NoRoot => write!(f, "schema has no entry point"),
            InterpError::NoSuchRule(r) => write!(f, "rule handle {} does not resolve", r.0),
            InterpError::Template(r) => write!(f, "rule handle {} is a generic template", r.0),
        }
    }
}

impl std::error::Error for InterpError {}

// ─── Entry points ─────────────────────────────────────────────────────────────

/// Match `cbor` against `schema`'s entry point under [`MatchPolicy::RFC`].
///
/// # Errors
///
/// Fails if `cbor` is not a single well-formed CBOR data item, or if the schema
/// has no entry point.
///
/// # Examples
///
/// ```
/// use tps_cddl::{build_cddl, ir, lex};
///
/// let cddl = build_cddl(lex("a = [* uint]").unwrap()).unwrap();
/// let schema = ir::lower(&cddl).schema;
///
/// // 0x82 0x01 0x02 — the array [1, 2].
/// let outcome = ir::interp::check(&schema, &[0x82, 0x01, 0x02]).unwrap();
/// assert!(outcome.matched && outcome.is_exact());
///
/// // [1, -1] — the second element is not a uint.
/// let outcome = ir::interp::check(&schema, &[0x82, 0x01, 0x20]).unwrap();
/// assert!(!outcome.matched);
/// ```
pub fn check(schema: &Schema, cbor: &[u8]) -> Result<Outcome, InterpError> {
    let root = schema.root().ok_or(InterpError::NoRoot)?;
    check_rule_with(schema, root, cbor, MatchPolicy::RFC)
}

/// Match `cbor` against a named rule under [`MatchPolicy::RFC`].
///
/// # Errors
///
/// As [`check`], and additionally if `rule` does not name a matchable rule.
pub fn check_rule(schema: &Schema, rule: RuleId, cbor: &[u8]) -> Result<Outcome, InterpError> {
    check_rule_with(schema, rule, cbor, MatchPolicy::RFC)
}

/// Match `cbor` against a named rule under an explicit policy.
///
/// # Errors
///
/// As [`check_rule`].
pub fn check_rule_with(
    schema: &Schema,
    rule: RuleId,
    cbor: &[u8],
    policy: MatchPolicy,
) -> Result<Outcome, InterpError> {
    let def = schema.rule(rule).ok_or(InterpError::NoSuchRule(rule))?;
    if def.is_template() {
        return Err(InterpError::Template(rule));
    }
    let item = Decoder::new(cbor)
        .decode()
        .map_err(|e| InterpError::NotCbor(e.to_string()))?;

    let mut interp = Interp {
        schema,
        policy,
        caveats: BTreeSet::new(),
        budget: STEP_BUDGET,
    };
    let matched = interp.rule(rule, &item);
    Ok(Outcome {
        matched,
        caveats: interp.caveats.into_iter().collect(),
    })
}

/// Work units a single match may consume before the verdict is abandoned.
///
/// A budget rather than a depth limit, because the expensive thing here is the
/// map-ordering search, whose cost is not a function of nesting depth. Set so
/// that every schema in this crate's corpus decides well inside it; reaching
/// it produces [`Caveat::BudgetExhausted`] rather than a wrong answer stated
/// confidently.
const STEP_BUDGET: u64 = 4_000_000;

/// Bound on recursion through nested groups and types.
///
/// Group splicing (pass L5) has already resolved named inclusions, so the only
/// group nesting left is what the author wrote literally, and the lexer caps
/// bracket depth well below this. The limit exists so that a hand-built or
/// deserialized schema cannot drive the matcher into a stack overflow.
const MAX_DEPTH: u32 = 128;

// ─── The interpreter ──────────────────────────────────────────────────────────

struct Interp<'a> {
    schema: &'a Schema,
    policy: MatchPolicy,
    caveats: BTreeSet<Caveat>,
    budget: u64,
}

impl Interp<'_> {
    /// Charge one unit of work, returning `false` once the budget is spent.
    fn step(&mut self) -> bool {
        if self.budget == 0 {
            self.caveats.insert(Caveat::BudgetExhausted);
            return false;
        }
        self.budget -= 1;
        true
    }

    fn note(&mut self, c: Caveat) {
        self.caveats.insert(c);
    }

    // ── Rules and nodes ───────────────────────────────────────────────────────

    fn rule(&mut self, rule: RuleId, item: &Item<'_>) -> bool {
        let Some(def) = self.schema.rule(rule) else {
            self.note(Caveat::Scaffolding("unresolved rule handle"));
            return false;
        };
        match def.body {
            RuleBody::Type(node) => self.node_at(node, item, 0),
            RuleBody::Group(_) => {
                // A group rule in a type position. RFC 8610 keeps types and
                // groups distinct, and what a tool should do when a schema
                // confuses them is design question S6.
                self.note(Caveat::KindMismatch("group rule matched as a type"));
                false
            }
        }
    }

    fn node_at(&mut self, id: NodeId, item: &Item<'_>, depth: u32) -> bool {
        if depth >= MAX_DEPTH || !self.step() {
            return false;
        }
        let Some(node) = self.schema.node(id).cloned() else {
            self.note(Caveat::Scaffolding("unresolved node handle"));
            return false;
        };
        let next = depth + 1;
        match node {
            Node::Any => true,

            Node::Ref(rule) => {
                let Some(def) = self.schema.rule(rule) else {
                    self.note(Caveat::Scaffolding("unresolved rule handle"));
                    return false;
                };
                match def.body {
                    RuleBody::Type(body) => self.node_at(body, item, next),
                    RuleBody::Group(_) => {
                        self.note(Caveat::KindMismatch("group rule referenced as a type"));
                        false
                    }
                }
            }

            Node::Lit(lit) => self.lit_eq(lit, item),

            Node::Range { lo, hi, inclusive } => self.range(lo, hi, inclusive, item),

            Node::Major { major, ref ai } => {
                major_of(item) == major && self.head_sel(ai, item, major)
            }

            Node::Tag { ref number, inner } => match item {
                Item::Tag(t) => {
                    self.head_num(number, t.tag)
                        && match t.item() {
                            Ok(inner_item) => self.node_at(inner, &inner_item, next),
                            Err(_) => false,
                        }
                }
                _ => false,
            },

            // Appendix C: "the first choice that matches wins". For a fixed
            // data item in a value position, trying the arms in order and
            // stopping at the first success gives the same verdict an
            // existential would; the readings differ only in which arm is
            // credited, which matters to diagnostics and not to conformance.
            Node::Choice { ref arms } => arms.iter().any(|&arm| self.node_at(arm, item, next)),

            Node::Array(group) => match item {
                Item::Array(a) => {
                    // Not sized from the array header: a header may claim a
                    // length the payload does not supply, and the iterator is
                    // the thing that knows.
                    let mut items = Vec::new();
                    for element in a.iter() {
                        match element {
                            Ok(e) => items.push(e),
                            Err(_) => return false,
                        }
                    }
                    self.match_array(group, &items, next)
                }
                _ => false,
            },

            Node::Map(group) => match item {
                Item::Map(m) => {
                    let mut pairs = Vec::new();
                    for pair in m.iter() {
                        match pair {
                            Ok(kv) => pairs.push(kv),
                            Err(_) => return false,
                        }
                    }
                    self.match_map(group, &pairs, next)
                }
                _ => false,
            },

            Node::Control {
                ref op,
                target,
                controller,
            } => self.control(op, target, controller, item, next),

            // The rest is lowering scaffolding, and
            // `validate(Strictness::Lowered)` guarantees a lowered schema has
            // none of it reachable — so arriving here is a pipeline defect
            // rather than bad input, and is reported as one.
            Node::Enum(_) => {
                self.note(Caveat::Scaffolding("unresolved `&` enumeration"));
                false
            }
            Node::Unwrap { .. } => {
                self.note(Caveat::Scaffolding("unresolved `~` unwrap"));
                false
            }
            Node::Inst { .. } => {
                self.note(Caveat::Scaffolding("uninstantiated generic"));
                false
            }
            Node::Param(_) => {
                self.note(Caveat::Scaffolding("unsubstituted generic parameter"));
                false
            }
            Node::Unresolved(_) => {
                self.note(Caveat::Scaffolding("unresolved name"));
                false
            }
        }
    }

    // ── Literals, ranges, numbers ─────────────────────────────────────────────

    /// Equality as RFC 8610 §3.8.6 defines it for `.eq`.
    ///
    /// The section is explicit that text and byte strings compare bytewise and
    /// never to each other, and that numbers compare by value but only within
    /// a class: "Numeric types ... are equal if their numeric value is equal
    /// and they are both integers or both floating-point values." So an
    /// integer literal does not match a float-encoded item of the same
    /// magnitude.
    fn lit_eq(&mut self, lit: LitId, item: &Item<'_>) -> bool {
        let Some(l) = self.schema.lit(lit) else {
            self.note(Caveat::Scaffolding("unresolved literal handle"));
            return false;
        };
        match l {
            Lit::Int(n) => int_of(item) == Some(i128::from(n)),
            // Bit equality would make `1.0` fail against an item encoded as
            // f32 rather than f64, which §3.8.6 compares by value.
            Lit::Float(bits) => float_of(item) == Some(f64::from_bits(bits)),
            Lit::Text(s) => match item {
                Item::Text(t) => self.schema.bytes(s).is_some_and(|b| b == t.as_bytes()),
                _ => false,
            },
            Lit::Bytes(s) => match item {
                Item::Bytes(b) => self.schema.bytes(s).is_some_and(|w| w == *b),
                _ => false,
            },
        }
    }

    /// `lo..hi` / `lo...hi`.
    ///
    /// Appendix C requires both bounds to be integers or both to be floats,
    /// and compares the item within that class.
    fn range(&mut self, lo: NodeId, hi: NodeId, inclusive: bool, item: &Item<'_>) -> bool {
        let (Some(lo_lit), Some(hi_lit)) = (self.as_lit(lo), self.as_lit(hi)) else {
            return false;
        };
        match (lo_lit, hi_lit) {
            (Lit::Int(a), Lit::Int(b)) => match int_of(item) {
                Some(v) => {
                    let (a, b) = (i128::from(a), i128::from(b));
                    v >= a && if inclusive { v <= b } else { v < b }
                }
                None => false,
            },
            (Lit::Float(a), Lit::Float(b)) => match float_of(item) {
                Some(v) => {
                    let (a, b) = (f64::from_bits(a), f64::from_bits(b));
                    v >= a && if inclusive { v <= b } else { v < b }
                }
                None => false,
            },
            // Appendix C does not define a mixed-class range. Lowering records
            // it faithfully; declining to invent a comparison for it here is
            // the honest response.
            _ => false,
        }
    }

    /// The literal a node denotes, following references.
    fn as_lit(&mut self, id: NodeId) -> Option<Lit> {
        if !self.step() {
            return None;
        }
        let schema = self.schema;
        match schema.resolve(id)? {
            (_, Node::Lit(l)) => schema.lit(*l),
            _ => None,
        }
    }

    // ── Head numbers and additional information ───────────────────────────────

    /// Whether a tag number satisfies a selector.
    fn head_num(&mut self, sel: &HeadSel, tag: u64) -> bool {
        match sel {
            HeadSel::Absent => true,
            HeadSel::Exact(n) => *n == tag,
            HeadSel::Range(lo, hi) => tag >= *lo && tag <= *hi,
            HeadSel::Set(items) => items.iter().any(|s| self.head_num(s, tag)),
            HeadSel::Dynamic(_) => {
                // RFC 9165 allows a tag number to be given by a type. Deciding
                // it needs the controller's value set, which is optimization
                // O1's business; what a decoder is expected to do with one is
                // design question S5.
                self.note(Caveat::DynamicHeadNumber);
                true
            }
        }
    }

    /// Whether an item's additional information satisfies a selector.
    fn head_sel(&mut self, sel: &HeadSel, item: &Item<'_>, major: u8) -> bool {
        if matches!(sel, HeadSel::Absent) {
            return true;
        }
        let Some(ai) = ai_of(item) else {
            self.note(Caveat::HeadInfoNotRecoverable { major });
            return true;
        };
        self.head_num(sel, ai)
    }

    // ── Control operators ─────────────────────────────────────────────────────

    fn control(
        &mut self,
        op: &CtlOp,
        target: NodeId,
        controller: NodeId,
        item: &Item<'_>,
        depth: u32,
    ) -> bool {
        match op {
            // §3.8.5: both are conjunctions at match time. `.within` *also*
            // asserts that the target is a subtype of the controller, which is
            // a static claim a tool may check (design question S9) and which
            // no single data item can witness.
            CtlOp::Within | CtlOp::And => {
                self.node_at(target, item, depth) && self.node_at(controller, item, depth)
            }

            CtlOp::Size => self.node_at(target, item, depth) && self.size(controller, item),
            CtlOp::Bits => self.node_at(target, item, depth) && self.bits(controller, item),
            CtlOp::Cbor => {
                self.node_at(target, item, depth) && self.embedded_cbor(controller, item, depth)
            }
            CtlOp::CborSeq => {
                self.node_at(target, item, depth) && self.embedded_cborseq(controller, item, depth)
            }

            CtlOp::Cmp(cmp) => {
                self.node_at(target, item, depth) && self.compare(*cmp, controller, item, depth)
            }

            // §3.8.6: `.default` is "a variant of the .ne control", and "the
            // implied .ne control is there to prevent this value from being
            // sent over the wire". So an item equal to the default is a
            // mismatch, not a redundant encoding.
            CtlOp::Default => {
                self.node_at(target, item, depth) && !self.node_at(controller, item, depth)
            }

            // Computed literals. The controller is an expression over literals
            // that optimization O1 folds; until it runs there is no value to
            // compare against, so the operator is not enforced.
            CtlOp::Plus | CtlOp::Cat | CtlOp::Det => {
                self.note(Caveat::ComputedLiteral(ctl_name(op).to_owned()));
                self.node_at(target, item, depth)
            }

            // Grammar-engine operators. Enforcing these means embedding a
            // regular-expression or ABNF engine, which is what design question
            // S7 asks a conforming tool to commit to.
            CtlOp::Regexp | CtlOp::Abnf | CtlOp::Abnfb => {
                self.note(Caveat::UnsupportedControl(ctl_name(op).to_owned()));
                self.node_at(target, item, depth)
            }

            // RFC 9165 §4: a feature is enabled or not by tool configuration,
            // not by the data item.
            CtlOp::Feature => {
                self.note(Caveat::UnsupportedControl(ctl_name(op).to_owned()));
                self.node_at(target, item, depth)
            }

            // An operator from the IANA registry that this crate does not
            // implement. Representable, per RFC 9165 §5, without being
            // enforceable.
            CtlOp::Other(sym) => {
                let name = self.schema.name(*sym).to_owned();
                self.note(Caveat::UnsupportedControl(name));
                self.node_at(target, item, depth)
            }
        }
    }

    /// `.size`, per RFC 8610 §3.8.1.
    ///
    /// Defined for text strings and byte strings, where it counts bytes, and
    /// for unsigned integers, where the section states `uint .size N` to be
    /// equivalent to `0...BYTES_N` with `BYTES_N == 256**N`. It is *not*
    /// defined for arrays or maps, so a `.size` applied to one constrains
    /// nothing.
    fn size(&mut self, controller: NodeId, item: &Item<'_>) -> bool {
        let len = match item {
            Item::Text(s) => s.len() as u64,
            Item::Bytes(b) => b.len() as u64,
            // The integer case is a bound on the value, not on a length.
            Item::Unsigned(_) | Item::Negative(_) => {
                return self.size_of_integer(controller, item);
            }
            _ => return true,
        };
        match self.int_bounds(controller) {
            Some((lo, hi)) => {
                let l = i128::from(len);
                l >= lo && l <= hi
            }
            // Not a statically known byte count, so there is nothing to
            // compare against.
            None => true,
        }
    }

    /// `uint .size N` read as the value range `0...256**N`.
    fn size_of_integer(&mut self, controller: NodeId, item: &Item<'_>) -> bool {
        let Some(v) = int_of(item) else { return true };
        if v < 0 {
            // The equivalence is stated for unsigned integers only.
            return false;
        }
        match self.int_bounds(controller) {
            // A byte count past 16 cannot bound any CBOR integer, so it is
            // vacuously satisfied rather than an error.
            Some((_, hi)) if (0..=16).contains(&hi) => v < 1i128 << (8 * hi as u32),
            Some(_) | None => true,
        }
    }

    /// The inclusive integer bounds a node denotes, if it is a literal or an
    /// integer range.
    fn int_bounds(&mut self, id: NodeId) -> Option<(i128, i128)> {
        if !self.step() {
            return None;
        }
        let node = self.schema.resolve(id)?.1.clone();
        match node {
            Node::Lit(l) => match self.schema.lit(l)? {
                Lit::Int(n) => Some((i128::from(n), i128::from(n))),
                _ => None,
            },
            Node::Range { lo, hi, inclusive } => {
                let (Some(Lit::Int(a)), Some(Lit::Int(b))) = (self.as_lit(lo), self.as_lit(hi))
                else {
                    return None;
                };
                Some((i128::from(a), i128::from(b) - i128::from(!inclusive)))
            }
            _ => None,
        }
    }

    /// `.bits`, per RFC 8610 §3.8.2: every bit set in the target must sit at a
    /// position the controller's value set contains.
    fn bits(&mut self, controller: NodeId, item: &Item<'_>) -> bool {
        let mut allowed = BTreeSet::new();
        if !self.collect_uints(controller, &mut allowed, 0) {
            // The controller is not statically enumerable, so there is no mask
            // to test against.
            return true;
        }
        let mut positions = Vec::new();
        match item {
            // §3.8.2 numbers bits from the big end of the byte string: bit 0
            // is the least significant bit of the *last* byte.
            Item::Bytes(bytes) => {
                for (i, byte) in bytes.iter().rev().enumerate() {
                    for b in 0..8u64 {
                        if byte & (1 << b) != 0 {
                            positions.push(i as u64 * 8 + b);
                        }
                    }
                }
            }
            Item::Unsigned(n) => {
                for b in 0..64u64 {
                    if n & (1 << b) != 0 {
                        positions.push(b);
                    }
                }
            }
            _ => return true,
        }
        positions.iter().all(|p| allowed.contains(p))
    }

    /// Collect the non-negative integers a node can denote.
    ///
    /// Returns `false` if the node is not a finite, small set of literals,
    /// which is the difference between "no bits are allowed" and "we cannot
    /// say".
    fn collect_uints(&mut self, id: NodeId, out: &mut BTreeSet<u64>, depth: u32) -> bool {
        if depth >= MAX_DEPTH || !self.step() {
            return false;
        }
        let Some(node) = self.schema.resolve(id).map(|(_, n)| n.clone()) else {
            return false;
        };
        match node {
            Node::Lit(l) => match self.schema.lit(l) {
                Some(Lit::Int(n)) if n >= 0 => {
                    out.insert(n as u64);
                    true
                }
                _ => false,
            },
            Node::Choice { arms } => arms.iter().all(|&a| self.collect_uints(a, out, depth + 1)),
            Node::Range { lo, hi, inclusive } => {
                let (Some(Lit::Int(a)), Some(Lit::Int(b))) = (self.as_lit(lo), self.as_lit(hi))
                else {
                    return false;
                };
                let hi_v = b - i64::from(!inclusive);
                // A very wide range is a legitimate `.bits` controller but not
                // one worth enumerating; saying so beats spending the budget.
                if a < 0 || hi_v < a || hi_v - a > 4096 {
                    return false;
                }
                for v in a..=hi_v {
                    out.insert(v as u64);
                }
                true
            }
            // An enumeration lowers to a choice of literals, so anything else
            // here is scaffolding rather than something to enumerate.
            _ => false,
        }
    }

    /// `.cbor`, per RFC 8610 §3.8.4: the byte string's content is itself a
    /// CBOR data item, matched against the controller.
    fn embedded_cbor(&mut self, controller: NodeId, item: &Item<'_>, depth: u32) -> bool {
        let Item::Bytes(payload) = item else {
            return false;
        };
        match Decoder::new(payload).decode() {
            Ok(inner) => self.node_at(controller, &inner, depth),
            Err(_) => false,
        }
    }

    /// `.cborseq`: the byte string's content is a CBOR sequence, matched as if
    /// it were the elements of the controller, which §3.8.4 requires to be an
    /// array type.
    fn embedded_cborseq(&mut self, controller: NodeId, item: &Item<'_>, depth: u32) -> bool {
        let Item::Bytes(payload) = item else {
            return false;
        };
        let Some(items) = decode_sequence(payload) else {
            return false;
        };
        let group = match self.schema.resolve(controller) {
            Some((_, Node::Array(g))) => *g,
            _ => return false,
        };
        self.match_array(group, &items, depth)
    }

    fn compare(&mut self, op: CmpOp, controller: NodeId, item: &Item<'_>, depth: u32) -> bool {
        match op {
            // §3.8.6 defines `.eq`/`.ne` for all types, by the same equality
            // the literal matcher implements.
            CmpOp::Eq => self.node_at(controller, item, depth),
            CmpOp::Ne => !self.node_at(controller, item, depth),
            // The orderings are defined "only for numeric types, as these have
            // a natural ordering relationship", and that ordering runs across
            // integers and floats alike — unlike equality, which §3.8.6 keeps
            // within a class.
            CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => {
                let Some(bound) = self.numeric_of(controller) else {
                    return true;
                };
                let Some(v) = num_of(item) else { return false };
                match op {
                    CmpOp::Lt => v < bound,
                    CmpOp::Le => v <= bound,
                    CmpOp::Gt => v > bound,
                    CmpOp::Ge => v >= bound,
                    CmpOp::Eq | CmpOp::Ne => {
                        unreachable!("the outer match restricts this to the four orderings")
                    }
                }
            }
        }
    }

    fn numeric_of(&mut self, id: NodeId) -> Option<f64> {
        match self.as_lit(id)? {
            Lit::Int(n) => Some(n as f64),
            Lit::Float(bits) => Some(f64::from_bits(bits)),
            Lit::Text(_) | Lit::Bytes(_) => None,
        }
    }

    // ── Arrays ────────────────────────────────────────────────────────────────

    /// Match a sequence of array elements against a group.
    ///
    /// Appendix C: an array matches when its elements, "taken as values and
    /// complemented by a wildcard (matches anything) key each", match the
    /// group. That wildcard key is why a member key written in an array
    /// position (`[a: int]`) places no constraint — every key type contains
    /// the wildcard — and so keys are not consulted here at all.
    fn match_array(&mut self, group: GroupId, items: &[Item<'_>], depth: u32) -> bool {
        match self.policy.occur {
            OccurPolicy::Backtrack => {
                let Some(nfa) = self.compile(group, items.len()) else {
                    return false;
                };
                let mut states = BTreeSet::new();
                nfa.close(nfa.start, &mut states);
                for item in items {
                    if !self.step() {
                        return false;
                    }
                    let mut next = BTreeSet::new();
                    for &s in &states {
                        for edge in &nfa.states[s as usize].edges {
                            if self.node_at(edge.value, item, depth) {
                                nfa.close(edge.target, &mut next);
                            }
                        }
                    }
                    if next.is_empty() {
                        return false;
                    }
                    states = next;
                }
                states.contains(&nfa.accept)
            }
            OccurPolicy::Committed => {
                let slots: Vec<Slot<'_, '_>> = items.iter().map(|i| (None, i)).collect();
                self.match_committed(group, &slots, Supply::Positional, depth)
            }
        }
    }

    // ── Maps ──────────────────────────────────────────────────────────────────

    /// Match a map's key/value pairs against a group.
    ///
    /// Under [`MapPolicy::Search`] this transliterates Appendix C — a map
    /// matches when its pairs "can be ordered in such a way that the resulting
    /// sequence matches the group expression" — by searching the orders
    /// directly, as a depth-first walk over which pair to place next. Under
    /// [`OccurPolicy::Backtrack`] that walk is pruned by the automaton's
    /// reachable state set, so an order is only extended while it is still
    /// viable rather than enumerated and then tested.
    fn match_map(&mut self, group: GroupId, pairs: &[(Item<'_>, Item<'_>)], depth: u32) -> bool {
        match (self.policy.map, self.policy.occur) {
            (MapPolicy::Search, OccurPolicy::Backtrack) => {
                let Some(nfa) = self.compile(group, pairs.len()) else {
                    return false;
                };
                let mut start = BTreeSet::new();
                nfa.close(nfa.start, &mut start);
                let mut used = vec![false; pairs.len()];
                self.map_search(&nfa, pairs, &mut used, &start, pairs.len(), depth)
            }
            (MapPolicy::Greedy, OccurPolicy::Backtrack) => {
                let Some(nfa) = self.compile(group, pairs.len()) else {
                    return false;
                };
                let mut states = BTreeSet::new();
                nfa.close(nfa.start, &mut states);
                self.map_ordered(&nfa, pairs, states, depth)
            }
            (map, OccurPolicy::Committed) => {
                let slots: Vec<Slot<'_, '_>> = pairs.iter().map(|(k, v)| (Some(k), v)).collect();
                let supply = match map {
                    MapPolicy::Search => Supply::AnyUnused,
                    MapPolicy::Greedy => Supply::Positional,
                };
                self.match_committed(group, &slots, supply, depth)
            }
        }
    }

    /// Depth-first search for an order of the remaining pairs that the
    /// automaton accepts.
    fn map_search(
        &mut self,
        nfa: &Nfa,
        pairs: &[(Item<'_>, Item<'_>)],
        used: &mut [bool],
        states: &BTreeSet<u32>,
        remaining: usize,
        depth: u32,
    ) -> bool {
        if !self.step() {
            return false;
        }
        if remaining == 0 {
            return states.contains(&nfa.accept);
        }
        for i in 0..pairs.len() {
            if used[i] {
                continue;
            }
            let (key, value) = &pairs[i];
            // A pair with nowhere to go is not a dead end for the search: a
            // different ordering may bring the automaton to a state that
            // accepts it. The cut is already accounted for inside `advance`,
            // which removes the transitions it has claimed.
            let next = self.advance(nfa, states, key, value, depth);
            if next.is_empty() {
                continue;
            }
            used[i] = true;
            let ok = self.map_search(nfa, pairs, used, &next, remaining - 1, depth);
            used[i] = false;
            if ok {
                return true;
            }
        }
        false
    }

    /// Feed the pairs through the automaton in the order the encoder wrote
    /// them.
    ///
    /// The one-pass reading of a map: no order is searched, so a map whose
    /// pairs happen to arrive in an unworkable order is rejected even though
    /// some permutation of it would match.
    fn map_ordered(
        &mut self,
        nfa: &Nfa,
        pairs: &[(Item<'_>, Item<'_>)],
        mut states: BTreeSet<u32>,
        depth: u32,
    ) -> bool {
        for (key, value) in pairs {
            if !self.step() {
                return false;
            }
            let next = self.advance(nfa, &states, key, value, depth);
            if next.is_empty() {
                return false;
            }
            states = next;
        }
        states.contains(&nfa.accept)
    }

    /// Advance the automaton over one key/value pair.
    ///
    /// RFC 8610 §3.5.4: once a cut entry's key has matched, the pair is
    /// committed to that entry, so a *different* entry must not be allowed to
    /// take it instead. That is why the matching transitions are gathered
    /// before any of them is taken — a transition is only kept if no cut in
    /// the same alternative has claimed the pair. The section's own example,
    /// `{? "optional-key" ^ => int, * tstr => any}`, is exactly this case: the
    /// wildcard transition matches, and the cut is what removes it.
    ///
    /// The scope of that claim is [`same_universe`], which is the part §3.5.4
    /// leaves open (design question S2).
    fn advance(
        &mut self,
        nfa: &Nfa,
        states: &BTreeSet<u32>,
        key: &Item<'_>,
        value: &Item<'_>,
        depth: u32,
    ) -> BTreeSet<u32> {
        let mut taken: Vec<(&[u32], u32)> = Vec::new();
        let mut claimed: Vec<&[u32]> = Vec::new();
        for &s in states {
            for edge in &nfa.states[s as usize].edges {
                if !self.key_matches(&edge.key, key, depth) {
                    continue;
                }
                if self.node_at(edge.value, value, depth) {
                    taken.push((&edge.scope, edge.target));
                } else if edge.cut {
                    claimed.push(&edge.scope);
                }
            }
        }
        let mut next = BTreeSet::new();
        for (scope, target) in taken {
            if claimed.iter().any(|c| same_universe(c, scope)) {
                continue;
            }
            nfa.close(target, &mut next);
        }
        next
    }

    /// Whether a map key satisfies an entry's member key.
    fn key_matches(&mut self, key: &Key, item: &Item<'_>, depth: u32) -> bool {
        match key {
            // Appendix C: "If the memberkey is not given, the entry can only
            // be used for matching arrays, not for maps."
            Key::None => false,
            Key::Lit(l) => self.lit_eq(*l, item),
            Key::Type(n) => self.node_at(*n, item, depth),
        }
    }

    // ── The committed engine ──────────────────────────────────────────────────

    /// Match `slots` against `group`, taking the longest run of each repeated
    /// group and never reconsidering it.
    fn match_committed(
        &mut self,
        group: GroupId,
        slots: &[Slot<'_, '_>],
        supply: Supply,
        depth: u32,
    ) -> bool {
        let mut st = Seq {
            slots,
            used: vec![false; slots.len()],
            pos: 0,
            consumed: 0,
            supply,
            cut: false,
        };
        let ok = self.seq_group(group, &mut st, depth);
        ok && !st.cut && st.consumed == slots.len()
    }

    /// A group: its choices in order, first one that matches wins.
    ///
    /// Trying the next choice after one fails is PEG, not backtracking. What
    /// PEG does not do — and what this engine therefore does not do either —
    /// is revisit a choice that succeeded once the *continuation* fails.
    fn seq_group(&mut self, group: GroupId, st: &mut Seq<'_, '_, '_>, depth: u32) -> bool {
        if st.cut || depth >= MAX_DEPTH || !self.step() {
            return false;
        }
        let Some(choices) = self.schema.group(group).map(|g| g.choices.to_vec()) else {
            return false;
        };
        if choices.is_empty() {
            // An empty group matches the empty sequence, which is what an
            // unplugged group socket is (RFC 8610 §3.9).
            return true;
        }
        // A cut belongs to the alternative it was written in, so each
        // alternative is tried with the cut state it was entered with, and a
        // cut only escapes the group if every alternative failed. A sibling
        // that matches makes the cut moot; see [`same_universe`] for the same
        // rule stated over the automaton.
        let entering = st.cut;
        let mut escaped = false;
        for choice in choices {
            st.cut = entering;
            let save = st.save();
            if self.seq_choice(choice, st, depth + 1) {
                return true;
            }
            escaped |= st.cut;
            st.restore(save);
        }
        st.cut = entering || escaped;
        false
    }

    fn seq_choice(&mut self, choice: ChoiceId, st: &mut Seq<'_, '_, '_>, depth: u32) -> bool {
        let Some(entries) = self.schema.choice(choice).map(|c| c.entries.to_vec()) else {
            return false;
        };
        entries.iter().all(|entry| self.seq_entry(entry, st, depth))
    }

    /// One entry: its lower bound, then as many further repetitions as will
    /// match.
    fn seq_entry(&mut self, entry: &Entry, st: &mut Seq<'_, '_, '_>, depth: u32) -> bool {
        if st.cut || !self.step() {
            return false;
        }
        let Occur { lo, hi } = entry.occur;
        // The grammar in §3.2 admits `3*2`, whose bounds exclude each other,
        // so this is input to be represented rather than a defect.
        if hi.is_some_and(|h| h < lo) {
            return false;
        }

        for _ in 0..lo {
            let before = st.consumed;
            let save = st.save();
            if !self.seq_body(entry, st, depth) {
                st.restore(save);
                return false;
            }
            if st.consumed == before {
                // The body matched without consuming anything, so every
                // further mandatory repetition would too. Stopping here is not
                // an approximation — the remaining repetitions are no-ops —
                // and it is what keeps `100000000*` from being a hang.
                break;
            }
        }

        let mut extra = 0u64;
        while hi.is_none_or(|h| lo.saturating_add(extra) < h) {
            let before = st.consumed;
            let save = st.save();
            if !self.seq_body(entry, st, depth) {
                st.restore(save);
                break;
            }
            if st.consumed == before {
                // A zero-width repetition would loop forever, and changes
                // nothing, so the run ends here.
                break;
            }
            extra += 1;
        }
        true
    }

    fn seq_body(&mut self, entry: &Entry, st: &mut Seq<'_, '_, '_>, depth: u32) -> bool {
        if let Some(g) = self.group_in_value_position(entry) {
            return self.seq_group(g, st, depth + 1);
        }
        match &entry.body {
            EntryBody::Value(node) => {
                let (key, node, cut) = (entry.key.clone(), *node, entry.cut);
                self.seq_take(&key, node, cut, st, depth)
            }
            // A sub-group repeats as a unit, which is why lowering keeps it
            // nested (RFC 8610 §3.2): inlining its entries into the enclosing
            // sequence would let repetitions interleave.
            EntryBody::Group(g) => self.seq_group(*g, st, depth + 1),
            EntryBody::Include { .. } => {
                self.note(Caveat::Scaffolding("unspliced group inclusion"));
                false
            }
        }
    }

    /// Consume one slot for a value entry.
    ///
    /// `cut` is honoured here as well as in the automaton, because a cut is
    /// not one of the readings [`MatchPolicy`] selects between: RFC 8610
    /// §3.5.4 states it outright. An engine that quietly dropped it would make
    /// the one-pass reading *more* permissive than the RFC one, which would be
    /// a defect masquerading as a policy difference.
    fn seq_take(
        &mut self,
        key: &Key,
        node: NodeId,
        cut: bool,
        st: &mut Seq<'_, '_, '_>,
        depth: u32,
    ) -> bool {
        match st.supply {
            Supply::Positional => {
                let Some(&(slot_key, value)) = st.slots.get(st.pos) else {
                    return false;
                };
                if !self.slot_key_matches(key, slot_key, depth) {
                    return false;
                }
                if !self.node_at(node, value, depth) {
                    // The key matched and the value did not, so a cut commits
                    // the pair to this entry and fails the whole map.
                    st.cut |= cut && slot_key.is_some();
                    return false;
                }
                st.pos += 1;
                st.consumed += 1;
                true
            }
            // Searching for a slot that fits, but committing to the first one
            // found. Backtracking over the choice of slot *and* committing to
            // occurrence counts is not a combination any single-pass decoder
            // implements, so this reading keeps the policy lattice total
            // without inventing an algorithm nobody would write.
            Supply::AnyUnused => {
                for i in 0..st.slots.len() {
                    if st.used[i] || !self.step() {
                        continue;
                    }
                    let (slot_key, value) = st.slots[i];
                    if !self.slot_key_matches(key, slot_key, depth) {
                        continue;
                    }
                    if self.node_at(node, value, depth) {
                        st.used[i] = true;
                        st.consumed += 1;
                        return true;
                    }
                    if cut && slot_key.is_some() {
                        st.cut = true;
                        return false;
                    }
                }
                false
            }
        }
    }

    /// The group an entry stands for, when it names a group rule from group
    /// position.
    ///
    /// `{$$socket}`, `[g]` with `g = (int, int)`, and `{g}` with
    /// `g = (x: int)` all reach the matcher as a value entry holding a
    /// [`Node::Ref`] to a rule whose body is a group, because splicing leaves
    /// a reference where the name was rather than copying the group in. The
    /// entry is still a group inclusion, so matching has to read it as one.
    ///
    /// Only an entry with no member key qualifies: `k: g` names a group where
    /// a type belongs, which is the kind confusion design question S6 is
    /// about, and is left to the `Node::Ref` arm of [`Interp::node_at`] to
    /// report.
    fn group_in_value_position(&self, entry: &Entry) -> Option<GroupId> {
        let EntryBody::Value(node) = entry.body else {
            return None;
        };
        if !matches!(entry.key, Key::None) {
            return None;
        }
        match self.schema.node(node)? {
            Node::Ref(rule) => match self.schema.rule(*rule)?.body {
                RuleBody::Group(g) => Some(g),
                RuleBody::Type(_) => None,
            },
            _ => None,
        }
    }

    /// Whether `group` can match the empty sequence, or `None` if the question
    /// ran past the recursion limit.
    ///
    /// Needed only to decide whether an occurrence whose lower bound exceeds
    /// the input is unsatisfiable. If every repetition must consume an item
    /// then `[3* int]` against a two-element array is exactly a mismatch; if a
    /// repetition can consume nothing then the surplus repetitions are free
    /// and the bound says nothing.
    fn nullable_group(&mut self, group: GroupId, depth: u32) -> Option<bool> {
        if depth >= MAX_DEPTH || !self.step() {
            return None;
        }
        let choices = self.schema.group(group)?.choices.to_vec();
        // No alternatives at all is the empty group, which matches the empty
        // sequence (RFC 8610 §3.9).
        if choices.is_empty() {
            return Some(true);
        }
        let mut known = Some(false);
        for choice in choices {
            let entries = self.schema.choice(choice)?.entries.to_vec();
            let mut all = Some(true);
            for entry in &entries {
                match self.nullable_entry(entry, depth + 1) {
                    Some(true) => {}
                    Some(false) => {
                        all = Some(false);
                        break;
                    }
                    None => all = None,
                }
            }
            match all {
                Some(true) => return Some(true),
                Some(false) => {}
                None => known = None,
            }
        }
        known
    }

    /// Whether one entry can match the empty sequence.
    fn nullable_entry(&mut self, entry: &Entry, depth: u32) -> Option<bool> {
        let Occur { lo, hi } = entry.occur;
        // Bounds that exclude each other match nothing at all, not even the
        // empty sequence.
        if hi.is_some_and(|h| h < lo) {
            return Some(false);
        }
        if lo == 0 {
            return Some(true);
        }
        if let Some(g) = self.group_in_value_position(entry) {
            return self.nullable_group(g, depth + 1);
        }
        match &entry.body {
            // A value entry always consumes an item.
            EntryBody::Value(_) => Some(false),
            EntryBody::Group(g) => self.nullable_group(*g, depth + 1),
            EntryBody::Include { .. } => None,
        }
    }

    /// Whether an entry's member key accepts a slot's key.
    ///
    /// `None` is an array element, which Appendix C complements with a
    /// wildcard key — so any member key, including none at all, is satisfied.
    fn slot_key_matches(&mut self, key: &Key, slot: Option<&Item<'_>>, depth: u32) -> bool {
        match slot {
            None => true,
            Some(k) => self.key_matches(key, k, depth),
        }
    }

    // ── Compiling a group to an automaton ─────────────────────────────────────

    /// Compile `group` into an automaton accepting the sequences it matches.
    ///
    /// `available` is how many items will be fed through it, which bounds how
    /// far a large or unbounded occurrence needs unrolling: an occurrence
    /// cannot consume more items than exist.
    fn compile(&mut self, group: GroupId, available: usize) -> Option<Nfa> {
        let mut nfa = Nfa {
            states: Vec::new(),
            start: 0,
            accept: 0,
        };
        let (start, accept) = {
            let mut builder = Builder {
                interp: self,
                nfa: &mut nfa,
                available,
                scope: Vec::new(),
            };
            builder.group(group, 0)?
        };
        nfa.start = start;
        nfa.accept = accept;
        Some(nfa)
    }
}

/// A key/value slot fed to the committed engine.
///
/// The key is `None` for an array element, which Appendix C complements with a
/// wildcard key.
type Slot<'i, 'd> = (Option<&'i Item<'d>>, &'i Item<'d>);

/// How the committed engine obtains the next slot.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Supply {
    /// Take the slot at the current position: array order, or a map's
    /// encounter order.
    Positional,
    /// Take the first slot not yet consumed that fits.
    AnyUnused,
}

/// The committed engine's cursor over the slots.
struct Seq<'i, 'd, 's> {
    slots: &'s [Slot<'i, 'd>],
    used: Vec<bool>,
    pos: usize,
    consumed: usize,
    supply: Supply,
    /// Set once a cut has claimed a pair, and deliberately not covered by
    /// [`Seq::save`]/[`Seq::restore`]: a cut survives the failure of the entry
    /// it was written on, which is the whole point of it. Its scope is managed
    /// by [`Interp::seq_group`], which is the only place a cut can stop
    /// mattering.
    cut: bool,
}

impl Seq<'_, '_, '_> {
    fn save(&self) -> (usize, usize, Vec<bool>) {
        (self.pos, self.consumed, self.used.clone())
    }

    fn restore(&mut self, (pos, consumed, used): (usize, usize, Vec<bool>)) {
        self.pos = pos;
        self.consumed = consumed;
        self.used = used;
    }
}

// ─── The automaton ────────────────────────────────────────────────────────────

/// A nondeterministic automaton over a group's entries.
///
/// States are program points in the group, not positions in the input, which
/// is what lets one automaton drive both an ordered walk (arrays, and maps
/// under [`MapPolicy::Greedy`]) and an order-searching one.
struct Nfa {
    states: Vec<NfaState>,
    start: u32,
    accept: u32,
}

#[derive(Default)]
struct NfaState {
    /// Transitions taken without consuming an item: group choices, and the
    /// skip and loop edges an occurrence indicator compiles to.
    eps: Vec<u32>,
    /// Transitions that consume one item.
    edges: Vec<NfaEdge>,
}

struct NfaEdge {
    key: Key,
    value: NodeId,
    cut: bool,
    target: u32,
    /// The chain of group-choice alternatives this edge sits inside, outermost
    /// first, each identified uniquely within the automaton.
    ///
    /// Only a cut needs this, and it needs it because a cut is a statement
    /// about one alternative and not about the map. See [`same_universe`].
    scope: Box<[u32]>,
}

/// Whether a cut in `cut_scope` can speak for an edge in `scope`.
///
/// Both are chains of uniquely-numbered group-choice alternatives from the
/// root of the group, so they describe the same alternative wherever they
/// agree. If one is a prefix of the other, one edge encloses the other and the
/// cut applies: a cut written inside parentheses still commits the pair, since
/// parentheses only group. If they diverge, the two edges are in *different*
/// alternatives of some group choice, and a cut in one says nothing about the
/// other — `{(a: int) // (a: tstr)}` must still accept `{"a": 1}` even though
/// the second alternative has a cut on the same key.
///
/// RFC 8610 §3.5.4 does not say which of these it means; this is the reading
/// design question S2 records, and the one that keeps a cut from turning a
/// group choice into a rejection.
fn same_universe(cut_scope: &[u32], scope: &[u32]) -> bool {
    cut_scope.iter().zip(scope).all(|(a, b)| a == b)
}

impl Nfa {
    /// Add `s` and everything reachable from it by epsilon transitions.
    fn close(&self, s: u32, out: &mut BTreeSet<u32>) {
        if !out.insert(s) {
            return;
        }
        let mut stack = vec![s];
        while let Some(cur) = stack.pop() {
            for &next in &self.states[cur as usize].eps {
                if out.insert(next) {
                    stack.push(next);
                }
            }
        }
    }
}

/// Builds an [`Nfa`] from a group, borrowing the interpreter for schema reads
/// and caveat recording.
struct Builder<'i, 'a> {
    interp: &'i mut Interp<'a>,
    nfa: &'i mut Nfa,
    available: usize,
    /// The group-choice alternatives currently being built, outermost first.
    ///
    /// Alternatives are identified by [`ChoiceId`], so an occurrence unrolled
    /// into several automaton stages keeps one scope across all of them. That
    /// is the syntactic reading: the cut was written once, in one alternative,
    /// and repeating the group does not make it a different cut.
    scope: Vec<u32>,
}

impl Builder<'_, '_> {
    fn fresh(&mut self) -> u32 {
        let id = self.nfa.states.len() as u32;
        self.nfa.states.push(NfaState::default());
        id
    }

    fn eps(&mut self, from: u32, to: u32) {
        self.nfa.states[from as usize].eps.push(to);
    }

    /// A group: a choice between its alternatives.
    fn group(&mut self, group: GroupId, depth: u32) -> Option<(u32, u32)> {
        if depth >= MAX_DEPTH || !self.interp.step() {
            return None;
        }
        let choices: Vec<ChoiceId> = self.interp.schema.group(group)?.choices.to_vec();
        let start = self.fresh();
        let accept = self.fresh();
        if choices.is_empty() {
            // An empty group matches the empty sequence (RFC 8610 §3.9).
            self.eps(start, accept);
            return Some((start, accept));
        }
        for choice in choices {
            self.scope.push(choice.0);
            let built = self.choice(choice, depth + 1);
            self.scope.pop();
            let (s, a) = built?;
            self.eps(start, s);
            self.eps(a, accept);
        }
        Some((start, accept))
    }

    /// One group choice: its entries in sequence.
    fn choice(&mut self, choice: ChoiceId, depth: u32) -> Option<(u32, u32)> {
        if !self.interp.step() {
            return None;
        }
        let entries: Vec<Entry> = self.interp.schema.choice(choice)?.entries.to_vec();
        let start = self.fresh();
        let mut cur = start;
        for entry in &entries {
            let (s, a) = self.entry(entry, depth)?;
            self.eps(cur, s);
            cur = a;
        }
        Some((start, cur))
    }

    /// One entry, with its occurrence indicator.
    ///
    /// Appendix C: an occurrence indicator "acts as a (possibly infinite)
    /// group choice that contains choices with the group repeated each of the
    /// occurrences times", so it becomes automaton structure rather than
    /// interpreter state.
    fn entry(&mut self, entry: &Entry, depth: u32) -> Option<(u32, u32)> {
        if !self.interp.step() {
            return None;
        }
        let start = self.fresh();
        let accept = self.fresh();
        let Occur { lo, hi } = entry.occur;

        // An occurrence whose bounds exclude each other matches nothing. The
        // grammar in §3.2 admits `3*2`, so this is input to be represented,
        // not a defect: an automaton with no path from start to accept.
        if hi.is_some_and(|h| h < lo) {
            return Some((start, accept));
        }

        // An occurrence cannot consume more items than will be fed through the
        // automaton, so unrolling past that adds only unreachable states. The
        // spare stage keeps room for a repeated group that matches no items.
        let cap = self.available as u64 + 1;
        let mandatory = lo.min(cap);
        if lo > cap {
            // More mandatory repetitions than there are items to feed them.
            // Either every repetition consumes an item, in which case this
            // cannot match and the automaton should have no path; or a
            // repetition can consume nothing, in which case the surplus
            // repetitions are satisfied for free and capping the unrolling is
            // exact.
            match self.interp.nullable_entry(entry, depth) {
                Some(true) => {}
                Some(false) => return Some((start, accept)),
                None => self.interp.note(Caveat::OccurrenceBeyondInput),
            }
        }

        let mut cur = start;
        for _ in 0..mandatory {
            let (s, a) = self.body(entry, depth)?;
            self.eps(cur, s);
            cur = a;
        }

        match hi {
            // Unbounded: a loop. Every iteration returns to the same point, so
            // the automaton stays finite however many times the group repeats.
            None => {
                let head = cur;
                let (s, a) = self.body(entry, depth)?;
                self.eps(head, s);
                self.eps(a, head);
                self.eps(head, accept);
            }
            // Bounded: unroll the optional stages, each of which may be the
            // last, so every stage boundary reaches the accept state.
            Some(h) => {
                let optional = (h - lo).min(cap.saturating_sub(mandatory));
                self.eps(cur, accept);
                for _ in 0..optional {
                    let (s, a) = self.body(entry, depth)?;
                    self.eps(cur, s);
                    self.eps(a, accept);
                    cur = a;
                }
            }
        }
        Some((start, accept))
    }

    /// One repetition of an entry's body.
    fn body(&mut self, entry: &Entry, depth: u32) -> Option<(u32, u32)> {
        // A group rule named from group position is a group, whatever shape
        // lowering left it in.
        if let Some(g) = self.interp.group_in_value_position(entry) {
            return self.group(g, depth + 1);
        }
        match &entry.body {
            EntryBody::Value(node) => {
                let s = self.fresh();
                let a = self.fresh();
                let scope = self.scope.clone().into_boxed_slice();
                self.nfa.states[s as usize].edges.push(NfaEdge {
                    key: entry.key.clone(),
                    value: *node,
                    cut: entry.cut,
                    target: a,
                    scope,
                });
                Some((s, a))
            }
            EntryBody::Group(g) => self.group(*g, depth + 1),
            EntryBody::Include { .. } => {
                self.interp
                    .note(Caveat::Scaffolding("unspliced group inclusion"));
                None
            }
        }
    }
}

// ─── Item inspection ──────────────────────────────────────────────────────────

fn major_of(item: &Item<'_>) -> u8 {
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

/// The additional information of an item, where a decoded item still carries
/// it.
///
/// For major type 7 the additional information *is* the item's identity, so it
/// is always recoverable. For the others it encodes the argument's width — one
/// of 0..=23 inline, or 24..=27 for a following 1, 2, 4, or 8 bytes — which
/// the decoder has consumed and normalized away by the time it yields an
/// `Item`. Recovering it would mean reading the raw head, and reporting it as
/// unrecoverable beats guessing that the encoder used the preferred form.
fn ai_of(item: &Item<'_>) -> Option<u64> {
    match item {
        Item::Bool(false) => Some(20),
        Item::Bool(true) => Some(21),
        Item::Null => Some(22),
        Item::Undefined => Some(23),
        Item::Simple(n) => Some(u64::from(*n)),
        Item::Float(Float::F16(_)) => Some(25),
        Item::Float(Float::F32(_)) => Some(26),
        Item::Float(Float::F64(_)) => Some(27),
        _ => None,
    }
}

/// An item's integer value, if it is one.
///
/// Deliberately does not accept a float: RFC 8610 §3.8.6 compares numbers for
/// equality only within a class, "both integers or both floating-point
/// values".
fn int_of(item: &Item<'_>) -> Option<i128> {
    match item {
        Item::Unsigned(n) => Some(i128::from(*n)),
        // `Item::Negative` already holds the value, not the encoded argument.
        Item::Negative(n) => Some(i128::from(*n)),
        _ => None,
    }
}

/// An item's floating-point value, if it is one.
fn float_of(item: &Item<'_>) -> Option<f64> {
    match item {
        Item::Float(Float::F16(bits)) => Some(crate::cbor_check::f16_to_f64(*bits)),
        Item::Float(Float::F32(bits)) => Some(f64::from(f32::from_bits(*bits))),
        Item::Float(Float::F64(bits)) => Some(f64::from_bits(*bits)),
        _ => None,
    }
}

/// An item's value as an `f64`, for the ordering comparisons.
fn num_of(item: &Item<'_>) -> Option<f64> {
    float_of(item).or_else(|| int_of(item).map(|v| v as f64))
}

/// Decode a CBOR sequence: items one after another until the input is spent.
fn decode_sequence(bytes: &[u8]) -> Option<Vec<Item<'_>>> {
    let mut dec = Decoder::new(bytes);
    let mut out = Vec::new();
    while dec.pos() < bytes.len() {
        match dec.next() {
            Ok(item) => out.push(item),
            Err(_) => return None,
        }
    }
    Some(out)
}

fn ctl_name(op: &CtlOp) -> &'static str {
    match op {
        CtlOp::Size => ".size",
        CtlOp::Bits => ".bits",
        CtlOp::Regexp => ".regexp",
        CtlOp::Cbor => ".cbor",
        CtlOp::CborSeq => ".cborseq",
        CtlOp::Within => ".within",
        CtlOp::And => ".and",
        CtlOp::Cmp(CmpOp::Lt) => ".lt",
        CtlOp::Cmp(CmpOp::Le) => ".le",
        CtlOp::Cmp(CmpOp::Gt) => ".gt",
        CtlOp::Cmp(CmpOp::Ge) => ".ge",
        CtlOp::Cmp(CmpOp::Eq) => ".eq",
        CtlOp::Cmp(CmpOp::Ne) => ".ne",
        CtlOp::Default => ".default",
        CtlOp::Plus => ".plus",
        CtlOp::Cat => ".cat",
        CtlOp::Det => ".det",
        CtlOp::Abnf => ".abnf",
        CtlOp::Abnfb => ".abnfb",
        CtlOp::Feature => ".feature",
        CtlOp::Other(_) => "unknown",
    }
}
