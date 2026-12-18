/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! IR node types — the resolved representation of a CDDL schema.
//!
//! Where [`crate::ast`] mirrors the RFC 8610 ABNF, these types mirror *matching
//! behaviour*. The grammar's layering (a `type1` that happens to carry no
//! constraint, a `type` that happens to hold one choice, a `ParenType` that
//! exists only to override precedence) carries no semantic weight and is
//! collapsed during lowering.
//!
//! See `CDDL_IR_DESIGN.md` §7 for the design rationale and §5 for the normative
//! RFC 8610 text each node derives from.

// ─── Identifiers ──────────────────────────────────────────────────────────────

/// Index of a [`Node`] in a [`crate::ir::Schema`]'s node arena.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

/// Index of a [`Group`] in a [`crate::ir::Schema`]'s group arena.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub u32);

/// Index of a [`GroupChoice`] in a [`crate::ir::Schema`]'s choice arena.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChoiceId(pub u32);

/// Index of a [`RuleDef`] in a [`crate::ir::Schema`]'s rule table.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RuleId(pub u32);

/// An interned identifier.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Symbol(pub u32);

/// An interned literal value.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LitId(pub u32);

/// An interned text or byte string payload.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StrId(pub u32);

/// Index into a [`crate::ir::ProvenanceTable`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProvId(pub u32);

// ─── Literals ─────────────────────────────────────────────────────────────────

/// A literal CDDL value, interned.
///
/// The AST's [`ByteEncoding`](crate::ast::ByteEncoding) is deliberately absent:
/// `h'01'`, `b64'AQ=='`, and `'\u{1}'` denote the same value and differ only as
/// source notation, which is the AST's concern rather than the IR's.
///
/// `Float` holds [`f64::to_bits`] so that literals can be hashed and compared
/// for interning. Two NaNs with different payloads therefore intern separately,
/// which is harmless: CDDL has no NaN literal syntax.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Lit {
    /// An integer literal.
    Int(i64),
    /// A floating-point literal, as raw bits.
    Float(u64),
    /// A text string literal.
    Text(StrId),
    /// A byte string literal.
    Bytes(StrId),
}

// ─── Selectors ────────────────────────────────────────────────────────────────

/// How a tag number or simple value is selected.
///
/// RFC 8610 permits only a literal `uint`; RFC 9682 §3.2 extends this to an
/// arbitrary type expression (`head-number = uint / ("<" type ">")`), motivated
/// by RFC 9277's tag range. A head-number that cannot be enumerated statically
/// becomes [`HeadSel::Dynamic`], which defeats tag-based dispatch — see
/// `CDDL_IR_DESIGN.md` §12 S5.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HeadSel {
    /// No head number given at all: `#6(...)` or `#7`.
    Absent,
    /// A single literal head number.
    Exact(u64),
    /// An inclusive range of head numbers.
    Range(u64, u64),
    /// A union of exact values and ranges.
    Set(Box<[HeadSel]>),
    /// A head number given as a type that is not statically enumerable.
    Dynamic(NodeId),
}

impl HeadSel {
    /// Whether this selector admits `n`.
    ///
    /// [`HeadSel::Absent`] admits every head number; [`HeadSel::Dynamic`]
    /// admits none, because deciding it needs the schema and a matcher. Callers
    /// holding a `Dynamic` must consult the referenced node instead.
    pub fn admits(&self, n: u64) -> bool {
        match self {
            HeadSel::Absent => true,
            HeadSel::Exact(v) => *v == n,
            HeadSel::Range(lo, hi) => (*lo..=*hi).contains(&n),
            HeadSel::Set(items) => items.iter().any(|s| s.admits(n)),
            HeadSel::Dynamic(_) => false,
        }
    }

    /// Whether this selector can be decided without consulting the schema.
    pub fn is_static(&self) -> bool {
        match self {
            HeadSel::Absent | HeadSel::Exact(_) | HeadSel::Range(..) => true,
            HeadSel::Set(items) => items.iter().all(HeadSel::is_static),
            HeadSel::Dynamic(_) => false,
        }
    }
}

// ─── Control operators ────────────────────────────────────────────────────────

/// A control operator, classified.
///
/// Control operators are CDDL's extension point (RFC 8610 §3.8, with the IANA
/// registry in §6.1), so this enum is necessarily open: an operator the crate
/// does not know becomes [`CtlOp::Other`]. The classification into
/// [`CtlClass`] is what lets the IR and its consumers behave safely on an
/// operator they do not individually implement — see `CDDL_IR_DESIGN.md` §12 S4,
/// which proposes that the IANA registry carry this classification.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CtlOp {
    /// `.size` — RFC 8610 §3.8.1.
    Size,
    /// `.bits` — RFC 8610 §3.8.2.
    Bits,
    /// `.regexp` — RFC 8610 §3.8.3.
    Regexp,
    /// `.cbor` — RFC 8610 §3.8.4.
    Cbor,
    /// `.cborseq` — RFC 8610 §3.8.4.
    CborSeq,
    /// `.within` — RFC 8610 §3.8.5.
    Within,
    /// `.and` — RFC 8610 §3.8.5.
    And,
    /// `.lt`, `.le`, `.gt`, `.ge`, `.eq`, `.ne` — RFC 8610 §3.8.6.
    Cmp(CmpOp),
    /// `.default` — RFC 8610 §3.8.6.
    Default,
    /// `.plus` — RFC 9165 §2.1.
    Plus,
    /// `.cat` — RFC 9165 §2.2.
    Cat,
    /// `.det` — RFC 9165 §2.3.
    Det,
    /// `.abnf` — RFC 9165 §3.
    Abnf,
    /// `.abnfb` — RFC 9165 §3.
    Abnfb,
    /// `.feature` — RFC 9165 §4.
    Feature,
    /// An operator this crate does not know, held by name.
    Other(Symbol),
}

/// Numeric and value comparison operators (RFC 8610 §3.8.6).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum CmpOp {
    /// `.lt`
    Lt,
    /// `.le`
    Le,
    /// `.gt`
    Gt,
    /// `.ge`
    Ge,
    /// `.eq`
    Eq,
    /// `.ne`
    Ne,
}

/// What kind of thing a control operator does, which is what a consumer needs
/// in order to handle an operator it does not individually implement.
///
/// `CDDL_IR_DESIGN.md` §12 S4 proposes this vocabulary for the IANA CDDL
/// Control Operators registry. It is recorded here as the implementation's
/// working classification, which that discussion would refine.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum CtlClass {
    /// Constrains the *value* of the target (`.lt`, `.eq`, `.default`).
    ValuePredicate,
    /// Constrains the *representation* of the target (`.size`, `.bits`).
    ReprPredicate,
    /// Interprets the target's bytes under another grammar (`.regexp`,
    /// `.abnf`, `.abnfb`, `.cbor`, `.cborseq`).
    Embedded,
    /// Computes a literal at schema-compile time (`.plus`, `.cat`, `.det`).
    Computed,
    /// Intersects the target with the controller (`.and`, `.within`).
    Intersection,
    /// Gates the target on a build-time feature (`.feature`).
    FeatureGate,
    /// Unknown: the operator is not in this crate's table.
    Unknown,
}

impl CtlOp {
    /// This operator's class.
    pub fn class(&self) -> CtlClass {
        match self {
            CtlOp::Size | CtlOp::Bits => CtlClass::ReprPredicate,
            CtlOp::Regexp | CtlOp::Cbor | CtlOp::CborSeq | CtlOp::Abnf | CtlOp::Abnfb => {
                CtlClass::Embedded
            }
            CtlOp::Within | CtlOp::And => CtlClass::Intersection,
            CtlOp::Cmp(_) | CtlOp::Default => CtlClass::ValuePredicate,
            CtlOp::Plus | CtlOp::Cat | CtlOp::Det => CtlClass::Computed,
            CtlOp::Feature => CtlClass::FeatureGate,
            CtlOp::Other(_) => CtlClass::Unknown,
        }
    }

    /// Resolve a control operator name, as written after the `.`, to a
    /// [`CtlOp`]. Unknown names become [`CtlOp::Other`] carrying `sym`.
    pub fn from_name(name: &str, sym: Symbol) -> Self {
        match name {
            "size" => CtlOp::Size,
            "bits" => CtlOp::Bits,
            "regexp" => CtlOp::Regexp,
            "cbor" => CtlOp::Cbor,
            "cborseq" => CtlOp::CborSeq,
            "within" => CtlOp::Within,
            "and" => CtlOp::And,
            "lt" => CtlOp::Cmp(CmpOp::Lt),
            "le" => CtlOp::Cmp(CmpOp::Le),
            "gt" => CtlOp::Cmp(CmpOp::Gt),
            "ge" => CtlOp::Cmp(CmpOp::Ge),
            "eq" => CtlOp::Cmp(CmpOp::Eq),
            "ne" => CtlOp::Cmp(CmpOp::Ne),
            "default" => CtlOp::Default,
            "plus" => CtlOp::Plus,
            "cat" => CtlOp::Cat,
            "det" => CtlOp::Det,
            "abnf" => CtlOp::Abnf,
            "abnfb" => CtlOp::Abnfb,
            "feature" => CtlOp::Feature,
            _ => CtlOp::Other(sym),
        }
    }
}

// ─── Nodes ────────────────────────────────────────────────────────────────────

/// A resolved type node.
///
/// Every CDDL type expression lowers to one of these. Unlike the AST there is
/// no separate "primitive type" node: RFC 8610's standard prelude (Appendix D)
/// defines every predefined name in terms of major-type syntax — `uint = #0`,
/// `tstr = #3`, `biguint = #6.2(bstr)`, `float16 = #7.25` — so the prelude is
/// lowered as ordinary rules and [`Node::Major`] carries the primitive layer.
/// This is also why the IR cannot repeat `gen_common`'s defect of typing
/// `biguint` as an integer: it lowers to a tagged byte string, structurally.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Node {
    /// `#` — any data item.
    Any,
    /// `#M` or `#M.ai` — a CBOR major type, optionally constrained to an
    /// additional-information value.
    Major {
        /// CBOR major type, 0..=7.
        major: u8,
        /// Additional information constraint, if given.
        ai: HeadSel,
    },
    /// A literal value, which matches only that value.
    Lit(LitId),
    /// `lo .. hi` / `lo ... hi` — a numeric range (RFC 8610 Appendix C
    /// requires both operands to be integers or both to be floats).
    Range {
        /// Lower bound, always included.
        lo: NodeId,
        /// Upper bound.
        hi: NodeId,
        /// Whether `hi` is included (`..`) or excluded (`...`).
        inclusive: bool,
    },
    /// `#6.N( type )` — a tagged data item.
    Tag {
        /// The tag number selector.
        number: HeadSel,
        /// The tagged type.
        inner: NodeId,
    },
    /// `a / b / ...` — an ordered choice.
    ///
    /// RFC 8610 Appendix C is normative that this "uses PEG semantics ...: the
    /// first choice that matches wins", so `arms` order is significant.
    ///
    /// An empty `arms` is the type that matches nothing. That is not a
    /// degenerate case to be avoided: RFC 8610 §3.9 states that when a socket
    /// has no definition at all, "there is no way to match the socket", and an
    /// empty choice says exactly that without a special node.
    Choice {
        /// Alternatives, in source order.
        arms: Box<[NodeId]>,
    },
    /// `{ group }` — a map.
    Map(GroupId),
    /// `[ group ]` — an array.
    Array(GroupId),
    /// `&( group )` or `& groupname` — the set of values the group's entries'
    /// value types can take (RFC 8610 §2.2.2.1).
    ///
    /// Held as a group rather than resolved during lowering because
    /// `& groupname` may name a group defined later in the document, or
    /// instantiated from a generic. Pass L5 splices the group and then rewrites
    /// this node into a [`Node::Choice`], so a well-formed schema holds none
    /// after lowering completes.
    Enum(GroupId),
    /// `~ typename` — unwrap (RFC 8610 §3.7).
    ///
    /// §3.7 is two-valued: unwrapping a map or an array yields a *group*, to be
    /// spliced into the enclosing map or array, while unwrapping a *tag* yields
    /// the tagged *type*, usable wherever a type is — the section's own example
    /// being `field4: ~time`, which is `field4: number` because the prelude has
    /// `time = #6.1(number)`.
    ///
    /// Which value applies depends on the target, not on where the `~` is
    /// written, so lowering cannot decide it: a keyless group entry becomes an
    /// [`EntryBody::Include`] with `unwrap` set and every other position becomes
    /// this node, and pass L5 resolves both against the same reading. Here that
    /// means rewriting the node to the tagged type; a group target has no
    /// meaning in a type position, there being nothing to splice it into, and is
    /// the one case L5 reports. `Schema::validate` reports any node that
    /// survives lowering, which after L5 is a bug rather than a diagnosis.
    Unwrap {
        /// The rule being unwrapped.
        rule: RuleId,
        /// Generic arguments, if it is generic.
        args: Box<[NodeId]>,
    },
    /// `target .op controller` — a control operator application.
    Control {
        /// The operator.
        op: CtlOp,
        /// The target type (left-hand side).
        target: NodeId,
        /// The controller type (right-hand side).
        controller: NodeId,
    },
    /// A reference to a named rule.
    ///
    /// Lowering emits these for every name; the inlining pass later replaces
    /// those that are not needed, leaving `Ref` only where recursion requires
    /// a real indirection.
    Ref(RuleId),
    /// A not-yet-expanded generic instantiation, `name<args>`.
    ///
    /// Monomorphization (pass L4) replaces every one of these with a
    /// [`Node::Ref`] to a freshly instantiated rule, so a well-formed schema
    /// holds none after lowering completes.
    Inst {
        /// The generic rule being instantiated.
        rule: RuleId,
        /// The type arguments, positionally matched to the rule's parameters.
        args: Box<[NodeId]>,
    },
    /// A reference to a generic parameter, by position.
    ///
    /// Only ever appears inside the body of a rule that declares generic
    /// parameters; monomorphization substitutes these away.
    Param(u16),
    /// A name that did not resolve to any rule.
    ///
    /// Retained rather than rejected at lowering so that `Schema::validate`
    /// can report every unresolved name at once, with provenance, instead of
    /// failing on the first.
    Unresolved(Symbol),
}

// ─── Groups ───────────────────────────────────────────────────────────────────

/// A group: one or more `//`-separated choices.
///
/// RFC 8610 Appendix C: a group "matches any sequence of key/value pairs that
/// matches any of the choices given (again using PEG semantics)", so `choices`
/// order is significant.
///
/// The two near-empty cases are distinct and both reachable:
///
/// * `choices: []` — zero alternatives, so nothing matches. This is an
///   unplugged group socket (RFC 8610 §3.9).
/// * one choice with no entries — the empty sequence matches. This is `()`.
///
/// Conflating them would make an unplugged `* $$socket` match vacuously
/// instead of failing, so they are kept apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Group {
    /// The `//`-separated alternatives, in source order.
    pub choices: Box<[ChoiceId]>,
}

impl Group {
    /// A group that nothing matches.
    pub fn nothing() -> Self {
        Group {
            choices: Box::new([]),
        }
    }

    /// Whether nothing can match this group.
    pub fn is_nothing(&self) -> bool {
        self.choices.is_empty()
    }
}

/// One alternative of a group: a sequence of entries.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GroupChoice {
    /// The entries, in source order.
    pub entries: Box<[Entry]>,
}

/// A single group entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Entry {
    /// How many times this entry may occur.
    ///
    /// Unlike the AST's `Option<Occur>`, this is total: an absent occurrence
    /// indicator is `Occur::EXACTLY_ONCE`, which removes the "no indicator
    /// means exactly once" special case from every consumer.
    pub occur: Occur,
    /// The member key, if any.
    pub key: Key,
    /// What this entry matches.
    pub body: EntryBody,
    /// Whether a key match on this entry commits (RFC 8610 §3.5.4).
    ///
    /// Materialized here rather than left for each consumer to re-derive: `:`
    /// implies a cut, and `^` requests one explicitly. Note that §3.5.4 defines
    /// cut as a property of *preceding entries in the group*, and how that
    /// propagates through group choices and spliced sub-groups is one of the
    /// questions for the WG (`CDDL_IR_DESIGN.md` §12 S2).
    pub cut: bool,
    /// Where this entry came from.
    pub prov: ProvId,
}

/// What a group entry matches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryBody {
    /// A value type: an array element, or a map member's value.
    Value(NodeId),
    /// A sub-group, matched [`Entry::occur`] times.
    ///
    /// This is a *permanent* IR shape, not scaffolding. RFC 8610 §3.2 says an
    /// occurrence indicator "modifies the group given to its right by
    /// requiring the group to match ... a certain number of times", so
    /// `* ( a, b )` requires `a, b` to repeat as a unit. Flattening it into
    /// `* a, * b` is not the same language — it admits `a, a, b` — so the
    /// nesting is kept whenever the occurrence is not exactly one. Pass L5
    /// flattens only the cases where it is sound.
    ///
    /// Keeping this shape is also what makes a recursive group rule
    /// representable: the sub-group is referenced by handle, not copied.
    Group(GroupId),
    /// A named group spliced in at this position, or a `~`-unwrapped type.
    ///
    /// Group splicing (pass L5) resolves these to [`EntryBody::Group`], so a
    /// well-formed schema holds none after lowering completes.
    Include {
        /// The rule being included.
        rule: RuleId,
        /// Generic arguments, if the rule is generic.
        args: Box<[NodeId]>,
        /// Whether this came from `~` (RFC 8610 §3.7), in which case `rule` is
        /// a type rule whose body must be a map or array and whose group is
        /// what gets spliced.
        unwrap: bool,
    },
}

/// A member key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// No key: an array element, or a group inclusion.
    None,
    /// A literal key — a bareword (`name:`) or a literal (`1:`, `"n" =>`).
    Lit(LitId),
    /// A type-valued key (`tstr => ...`).
    Type(NodeId),
}

/// An occurrence indicator, as a closed interval with an optional upper bound.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct Occur {
    /// Minimum repetitions.
    pub lo: u64,
    /// Maximum repetitions, or `None` if unbounded.
    pub hi: Option<u64>,
}

impl Occur {
    /// No occurrence indicator: exactly once.
    pub const EXACTLY_ONCE: Occur = Occur { lo: 1, hi: Some(1) };
    /// `?` — zero or one.
    pub const OPTIONAL: Occur = Occur { lo: 0, hi: Some(1) };
    /// `*` — zero or more.
    pub const ZERO_OR_MORE: Occur = Occur { lo: 0, hi: None };
    /// `+` — one or more.
    pub const ONE_OR_MORE: Occur = Occur { lo: 1, hi: None };

    /// Whether this indicator permits zero repetitions.
    pub fn allows_zero(&self) -> bool {
        self.lo == 0
    }

    /// Whether this indicator permits more than one repetition.
    pub fn is_repeating(&self) -> bool {
        self.hi.is_none_or(|hi| hi > 1)
    }

    /// Whether this indicator is satisfiable at all: an upper bound below the
    /// lower bound (`3*1`) can never be met.
    pub fn is_satisfiable(&self) -> bool {
        self.hi.is_none_or(|hi| hi >= self.lo)
    }
}

// ─── Rules ────────────────────────────────────────────────────────────────────

/// Whether a rule names a type or a group.
///
/// RFC 8610 Appendix C notes this "isn't always determined by syntax alone" and
/// that deciding it "may need to span several levels of rule definitions". It
/// specifies no algorithm; pass L3 computes a least fixpoint over the reference
/// graph. [`Kind::Either`] records the genuinely ambiguous case the RFC itself
/// raises (`a = (b)`), which is resolved per use site — see
/// `CDDL_IR_DESIGN.md` §12 S6.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Not yet decided (the fixpoint's bottom element).
    Unknown,
    /// Names a type.
    Type,
    /// Names a group.
    Group,
    /// Usable as either, resolved at the use site.
    Either,
}

/// Where a rule came from.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum Origin {
    /// RFC 8610 Appendix D standard prelude.
    Prelude,
    /// The document under compilation.
    Document,
    /// Created by monomorphizing a generic rule (pass L4).
    Instantiated(RuleId),
}

/// A rule's right-hand side.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RuleBody {
    /// A type rule.
    Type(NodeId),
    /// A group rule.
    Group(GroupId),
}

/// A resolved rule definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RuleDef {
    /// The rule's name.
    pub name: Symbol,
    /// Whether it names a type or a group.
    pub kind: Kind,
    /// Generic parameter names, empty for a non-generic rule.
    ///
    /// A rule with parameters is a template: it is never matched directly, only
    /// instantiated. Monomorphization leaves these rules in place (so
    /// diagnostics can still name them) but marks them
    /// [`RuleDef::is_template`].
    pub params: Box<[Symbol]>,
    /// The right-hand side.
    pub body: RuleBody,
    /// Where the rule came from.
    pub origin: Origin,
    /// Where it was written.
    pub prov: ProvId,
}

impl RuleDef {
    /// Whether this rule is a generic template rather than a matchable rule.
    pub fn is_template(&self) -> bool {
        !self.params.is_empty()
    }
}
