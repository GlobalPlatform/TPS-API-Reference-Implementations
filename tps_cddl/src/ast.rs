/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Abstract Syntax Tree node types for CDDL (RFC 8610).
//!
//! Each node carries a [`Span`] recording its byte offsets in the source so
//! that diagnostics can point back to the right location.

/// Byte-offset span into the original source string.
///
/// Used in all AST nodes so diagnostic messages can point back to the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// Byte offset of the first character (inclusive).
    pub start: usize,
    /// Byte offset just past the last character (exclusive).
    pub end: usize,
}

impl Span {
    /// Create a new span from start and end byte offsets.
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

impl From<pest::Span<'_>> for Span {
    fn from(s: pest::Span<'_>) -> Self {
        Self::new(s.start(), s.end())
    }
}

/// Convert a byte offset into `source` to a 1-based `(line, column)` pair.
///
/// `offset` is clamped to `source.len()` if it runs past the end. Both line
/// and column are 1-based, matching common editor/diagnostic conventions.
/// Column counts UTF-8 bytes since the last newline (or start of source),
/// not Unicode scalar values or grapheme clusters.
///
/// # Examples
///
/// ```
/// use tps_cddl::ast::offset_to_line_col;
///
/// assert_eq!(offset_to_line_col("abc", 0), (1, 1));
/// assert_eq!(offset_to_line_col("ab\ncd", 3), (2, 1));
/// assert_eq!(offset_to_line_col("", 0), (1, 1));
/// ```
pub fn offset_to_line_col(source: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(source.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for &b in source.as_bytes().iter().take(offset) {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

// ─── Top-level ────────────────────────────────────────────────────────────────

/// A complete CDDL document: one or more rules.
///
/// Obtain a `Cddl` value by calling [`crate::lex`] followed by [`crate::build_cddl`].
///
/// # Examples
///
/// ```
/// use tps_cddl::{lex, build_cddl};
///
/// let pairs = lex("color = \"red\" / \"green\" / \"blue\"").unwrap();
/// let cddl = build_cddl(pairs).unwrap();
/// assert_eq!(cddl.rules.len(), 1);
/// assert_eq!(cddl.rules[0].name, "color");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Cddl {
    /// All rules in document order.
    pub rules: Vec<Rule>,
    /// Span covering the entire document.
    pub span: Span,
}

// ─── Rules ────────────────────────────────────────────────────────────────────

/// A single CDDL rule (type rule or group rule).
///
/// Rules are the top-level definitions in a CDDL document.  The [`Assignment`]
/// field indicates whether this is a fresh definition (`=`) or an additive
/// extension (`/=` / `//=`).
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    /// The rule name (identifier on the left-hand side).
    pub name: String,
    /// Generic type parameters, if any (e.g. `<a, b>` in `pair<a,b> = [a, b]`).
    pub generic_parm: Option<GenericParm>,
    /// Assignment operator: `=`, `/=`, or `//=`.
    pub assignment: Assignment,
    /// The right-hand side.
    pub body: RuleBody,
    /// Source span of the entire rule.
    pub span: Span,
}

/// The right-hand side of a rule.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleBody {
    /// Type rule: `name = type` or `name /= type`
    Type(Type),
    /// Group rule: `name = grpent` or `name //= grpent`
    Group(GrpEnt),
}

/// Assignment operator kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assignment {
    /// `=`  — define or redefine
    Assign,
    /// `/=` — extend a type choice
    TypeExtend,
    /// `//=` — extend a group choice
    GroupExtend,
}

// ─── Generic parameters / arguments ──────────────────────────────────────────

/// `<id, id, ...>` in a rule definition.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericParm {
    /// The parameter names, in declaration order.
    pub params: Vec<String>,
    /// Span of the whole `<...>` parameter list.
    pub span: Span,
}

/// `<type1, type1, ...>` at a use site.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericArg {
    /// The argument types, in use-site order.
    pub args: Vec<Type1>,
    /// Span of the whole `<...>` argument list.
    pub span: Span,
}

// ─── Type expressions ─────────────────────────────────────────────────────────

/// `type1 / type1 / ...` — ordered choice (union).
#[derive(Debug, Clone, PartialEq)]
pub struct Type {
    /// The alternatives, in source order.
    pub choices: Vec<Type1>,
    /// Span of the whole type expression.
    pub span: Span,
}

/// `type2 [rangeop/ctlop type2]` — a type with optional constraint.
#[derive(Debug, Clone, PartialEq)]
pub struct Type1 {
    /// The base type term.
    pub base: Type2,
    /// The optional range/control-operator constraint, if present.
    pub constraint: Option<Constraint>,
    /// Span of the whole `type1` expression.
    pub span: Span,
}

/// Optional constraint appended to a `type1`.
#[derive(Debug, Clone, PartialEq)]
pub struct Constraint {
    /// The range or control operator applied.
    pub op: ConstraintOp,
    /// The right-hand operand of the constraint.
    pub target: Type2,
    /// Span of the whole constraint.
    pub span: Span,
}

/// The operator in a constraint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintOp {
    /// `..`  — inclusive range
    RangeInclusive,
    /// `...` — exclusive range
    RangeExclusive,
    /// `.name` — control operator
    Control(String),
}

/// A tag or simple-value number: either a literal `uint` (RFC 8610) or a
/// type expression (RFC 9682 §3.2).
#[derive(Debug, Clone, PartialEq)]
pub enum HeadNumber {
    /// A literal `uint` head-number.
    Literal(u64),
    /// `<type>` — non-literal head-number, requires `--rfc9682`.
    Type(Box<Type>),
}

/// A single type term — the most specific type expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Type2 {
    /// A literal value: integer, float, text, bytes.
    Value(Value),
    /// A reference to a named type, with optional generic arguments.
    Typename {
        /// The referenced type name.
        name: String,
        /// Generic arguments supplied at this use site, if any.
        args: Option<GenericArg>,
        /// Span of the whole `typename` reference.
        span: Span,
    },
    /// `( type )` — parenthesised group.
    ParenType(Box<Type>),
    /// `{ group }` — map.
    Map(Group),
    /// `[ group ]` — array.
    Array(Group),
    /// `~ typename` — unwrap operator.
    Unwrap {
        /// The unwrapped type's name.
        name: String,
        /// Generic arguments supplied at this use site, if any.
        args: Option<GenericArg>,
        /// Span of the whole `~ typename` expression.
        span: Span,
    },
    /// `&( group )` — enumeration from inline group.
    EnumGroup(Group),
    /// `& groupname` — enumeration from named group.
    EnumRef {
        /// The referenced group name.
        name: String,
        /// Generic arguments supplied at this use site, if any.
        args: Option<GenericArg>,
        /// Span of the whole `& groupname` expression.
        span: Span,
    },
    /// `#6.N( type )` — tagged item; tag number is a literal or (RFC 9682) a type expression.
    Tagged {
        /// The tag number, or `None` for an unnumbered `#6( type )`.
        tag: Option<HeadNumber>,
        /// The tagged inner type.
        inner: Box<Type>,
        /// Span of the whole tagged expression.
        span: Span,
    },
    /// `#M.N` or `#7.head-number` — major type with additional info.
    MajorType {
        /// The CBOR major type number.
        major: u8,
        /// The additional-information value, or `None` if unspecified.
        ai: Option<HeadNumber>,
        /// Span of the whole major-type expression.
        span: Span,
    },
    /// `#` — any CBOR data item.
    Any(Span),
}

// ─── Groups ───────────────────────────────────────────────────────────────────

/// A group: one or more group choices separated by `//`.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// The `//`-separated alternatives, in source order.
    pub choices: Vec<GrpChoice>,
    /// Span of the whole group.
    pub span: Span,
}

/// A single group choice: a sequence of group entries.
#[derive(Debug, Clone, PartialEq)]
pub struct GrpChoice {
    /// The entries making up this choice, in source order.
    pub entries: Vec<GrpEnt>,
    /// Span of the whole group choice.
    pub span: Span,
}

/// A group entry: optional occurrence, optional member key, and type or group ref.
#[derive(Debug, Clone, PartialEq)]
pub struct GrpEnt {
    /// The occurrence constraint prefix, if any.
    pub occur: Option<Occur>,
    /// The member key, if this entry is a map/array key-value pair.
    pub key: Option<MemberKey>,
    /// The entry's type or group reference body.
    pub entry: GrpEntBody,
    /// Span of the whole group entry.
    pub span: Span,
}

/// The body of a group entry.
#[derive(Debug, Clone, PartialEq)]
pub enum GrpEntBody {
    /// Inline type expression.
    Type(Type),
    /// Reference to a named group.
    GroupRef {
        /// The referenced group name.
        name: String,
        /// Generic arguments supplied at this use site, if any.
        args: Option<GenericArg>,
        /// Span of the whole group reference.
        span: Span,
    },
    /// Inline `( group )`.
    InlineGroup(Group),
}

/// The key part of a member entry.
#[derive(Debug, Clone, PartialEq)]
pub enum MemberKey {
    /// `type1 [^] =>` — type-based key.
    Type {
        /// The key's type expression.
        key: Box<Type1>,
        /// Whether the `^` cut operator was present.
        cut: bool,
        /// Span of the whole member key.
        span: Span,
    },
    /// `bareword :` — shorthand text key.
    Bareword {
        /// The bareword text.
        name: String,
        /// Span of the whole `bareword :` key.
        span: Span,
    },
    /// `value :` — literal key.
    Value {
        /// The literal key value.
        key: Value,
        /// Span of the whole `value :` key.
        span: Span,
    },
}

// ─── Occurrence ───────────────────────────────────────────────────────────────

/// Occurrence constraint on a group entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Occur {
    /// `?`  — zero or one.
    Optional,
    /// `+`  — one or more.
    OneOrMore,
    /// `n*m` — bounded repetition (None = open-ended).
    Bounded {
        /// The lower bound, or `None` for an open lower bound.
        lower: Option<u64>,
        /// The upper bound, or `None` for an open upper bound.
        upper: Option<u64>,
    },
}

// ─── Values ───────────────────────────────────────────────────────────────────

/// A literal value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Integer literal (parsed from decimal, hex, or binary).
    Int(i64),
    /// Floating-point literal.
    Float(f64),
    /// Text string literal.
    Text(String),
    /// Byte string literal (raw, hex-encoded, or base64-encoded).
    Bytes(ByteStr),
}

/// A byte string value, together with its original encoding notation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteStr {
    /// The notation the byte string was written in.
    pub encoding: ByteEncoding,
    /// The decoded byte string value.
    pub bytes: Vec<u8>,
}

/// How a byte string was written in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByteEncoding {
    /// `'...'` — raw UTF-8 bytes.
    Raw,
    /// `h'...'` — hexadecimal.
    Hex,
    /// `b64'...'` — base64.
    Base64,
}

// ─── Group resolution ─────────────────────────────────────────────────────────

/// One element of a group, with the structure a flat entry list cannot hold.
///
/// Resolving a group used to mean *flattening* it: a spliced or inline group's
/// entries were copied into the enclosing entry list, its occurrence indicator
/// was spread over them one at a time, and all but the first arm of its group
/// choice was dropped. Each of those three losses was a conformance defect —
/// `CBOR_CHECK_DEFECTS.md` D12, D6 and D10 respectively — and they shared one
/// cause, because a `Vec<GrpEnt>` cannot say "these three entries repeat
/// together, choosing an arm each time". RFC 8610 §3.2 makes that the unit:
/// "a group entry with an occurrence indicator matches sequences of name/value
/// pairs that are composed by concatenating a number of sequences that the
/// basic group entry matches".
///
/// So the group is kept. A matcher walks these nodes in order and runs its
/// occurrence loop around a whole [`GroupNode::Group`], re-entering it for each
/// repetition.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupNode {
    /// A single group entry, matched against one data item in an array or one
    /// pair in a map, under its own occurrence indicator.
    Entry(GrpEnt),
    /// A group spliced in at this position, kept whole.
    Group {
        /// The occurrence indicator written on the splice, which modifies the
        /// group as a unit.
        occur: Option<Occur>,
        /// One entry list per arm of the group choice this splice offers,
        /// always at least one. A matcher tries them in turn and each
        /// repetition chooses independently (RFC 8610 §2.2.2.2).
        arms: Vec<Vec<GroupNode>>,
    },
}

/// How deep a group may be resolved before the nesting is assumed pathological.
///
/// `a = (1, a)` is syntactically legal and resolves forever. Past the bound the
/// entries are left unresolved, which under-constrains rather than loops; see
/// `CDDL_IR_DESIGN.md` §12 S3 for why the limit is arbitrary.
const MAX_GROUP_DEPTH: u8 = 8;

/// Which container a group is being resolved for.
///
/// The two differ in one place only: what becomes of a keyless entry that does
/// not resolve to a group. In an array it is still an element — `[* label]`
/// referencing an ordinary type rule is a positional match against `label` — so
/// it is kept. In a map it is not an entry at all: RFC 8610 Appendix C gives a
/// keyless map entry a wildcard key, which no pair can match, so it is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupContext {
    Array,
    Map,
}

/// Resolve the group inclusions in a map group into [`GroupNode`]s, so that a
/// schema like `PersonalData = { ? name: tstr, NameComponents, ? age: uint }`
/// matches `NameComponents`' own entries against the map's pairs rather than
/// treating the bare name as a single entry.
///
/// An unwrapped name, `~Foo`, is resolved here too when [`resolve_unwrap`]
/// resolves it to a group: that is RFC 8610 §3.7's group reading, and a map is
/// one of the two places it has a meaning. Its tag reading yields a *type*
/// rather than a group, so such an entry is left in place for the per-entry
/// path to report.
///
/// Called by both the CBOR checker and the JSON checker before map matching.
pub fn resolve_map_group(cddl: &Cddl, entries: &[GrpEnt]) -> Vec<GroupNode> {
    resolve_group(cddl, entries, GroupContext::Map, 0)
}

/// Resolve the group inclusions in an array group into [`GroupNode`]s, so that
/// `COSE_Sign1 = [ Headers, payload: bstr / nil, signature: bstr ]` with
/// `Headers = ( protected: ..., unprotected: ... )` matches `Headers`' entries
/// positionally rather than against one array element.
///
/// A bare `Foo` entry with no key is only a group inclusion when `Foo` resolves
/// to a named *group* rule; otherwise it stays an entry so the per-element path
/// still matches it as the type it names. Per the parser (`build_grpent`), such
/// an entry arrives as `GrpEntBody::Type` with a bare typename, because `type_`
/// matches before `groupname` in the grammar.
///
/// `~Foo` is resolved on the same terms as in [`resolve_map_group`].
///
/// Called by both the CBOR checker and the JSON checker before array matching.
pub fn resolve_array_group(cddl: &Cddl, entries: &[GrpEnt]) -> Vec<GroupNode> {
    resolve_group(cddl, entries, GroupContext::Array, 0)
}

fn resolve_group(
    cddl: &Cddl,
    entries: &[GrpEnt],
    context: GroupContext,
    depth: u8,
) -> Vec<GroupNode> {
    if depth >= MAX_GROUP_DEPTH {
        return entries.iter().cloned().map(GroupNode::Entry).collect();
    }
    let mut out = Vec::new();
    for entry in entries {
        // A keyed entry is a map member or an array element in its own right:
        // whatever its body, the key binds it to one pair and there is nothing
        // to splice.
        if entry.key.is_some() {
            out.push(GroupNode::Entry(entry.clone()));
            continue;
        }
        let arms = match &entry.entry {
            GrpEntBody::GroupRef { name, .. } => group_arms(cddl, name),
            GrpEntBody::InlineGroup(g) => Some(choice_arms(g)),
            GrpEntBody::Type(ty) if ty.choices.len() == 1 && ty.choices[0].constraint.is_none() => {
                match &ty.choices[0].base {
                    Type2::Typename {
                        name, args: None, ..
                    } => group_arms(cddl, name),
                    // RFC 8610 §3.7: `~b` where `b` is a map or array splices
                    // `b`'s own entries in here.
                    Type2::Unwrap {
                        name, args: None, ..
                    } => match resolve_unwrap(cddl, name) {
                        UnwrapTarget::Group(g) => Some(choice_arms(g)),
                        _ => None,
                    },
                    _ => None,
                }
            }
            GrpEntBody::Type(_) => None,
        };
        match arms {
            Some(arms) => out.push(GroupNode::Group {
                occur: entry.occur.clone(),
                arms: arms
                    .into_iter()
                    .map(|arm| resolve_group(cddl, &arm, context, depth + 1))
                    .collect(),
            }),
            None => match context {
                GroupContext::Array => out.push(GroupNode::Entry(entry.clone())),
                // Not a resolvable group inclusion, and not a map entry either.
                GroupContext::Map => {}
            },
        }
    }
    out
}

/// The arms a written group offers, one per group choice (RFC 8610 §2.2.2.2).
fn choice_arms(g: &Group) -> Vec<Vec<GrpEnt>> {
    g.choices.iter().map(|c| c.entries.clone()).collect()
}

/// Resolve a named group from the CDDL document into the arms it offers, or
/// `None` if the name is not a group rule.
///
/// Two separate `//`s are collected here. A group name can be defined by more
/// than one [`Rule`] when it is built via `//=` extension (RFC 8610 §3.9's
/// "group socket/plug" idiom), and §3.9 says what those statements then are:
/// "the group socket is a group choice between all the groups that have been
/// added to it". Each statement is therefore an alternative, not a contribution
/// to one concatenated group — that was D11. And each statement's own body may
/// itself be a group choice, `$$ext //= (1 => int // 2 => int)`, every arm of
/// which the socket offers in turn — losing all but the first was D10. A choice
/// of choices is a choice, so both flatten into one list of arms.
fn group_arms(cddl: &Cddl, name: &str) -> Option<Vec<Vec<GrpEnt>>> {
    let mut found = false;
    let mut out = Vec::new();
    for r in cddl.rules.iter().filter(|r| r.name == name) {
        if let RuleBody::Group(grp_ent) = &r.body
            && let GrpEntBody::InlineGroup(g) = &grp_ent.entry
        {
            found = true;
            out.extend(choice_arms(g));
        }
    }
    if !found {
        return None;
    }
    // A group rule with no choices at all constrains nothing. One empty arm
    // says that; no arms at all would say the opposite — a group nothing can
    // satisfy — and would make a mandatory splice of it unmatchable.
    if out.is_empty() {
        out.push(Vec::new());
    }
    Some(out)
}

// ─── Unwrap (`~`) resolution ──────────────────────────────────────────────

/// What `~name` denotes, per RFC 8610 §3.7.
///
/// The unwrap operator is *two-valued*: which of these two arms applies
/// depends entirely on the shape of the rule being unwrapped, not on where
/// the `~` is written.
#[derive(Debug, Clone, PartialEq)]
pub enum UnwrapTarget<'a> {
    /// `~t` where `t` is a tag (`t = #6.N(T)`) — the result is the tagged
    /// *type* `T`, usable anywhere a type is. RFC 8610 §3.7's own example is
    /// `field4: ~time`, which is `field4: number` because the prelude has
    /// `time = #6.1(number)`.
    ///
    /// `None` is a tag with no content type (`#6`, `#6.N`), whose unwrap is
    /// "any CBOR data item".
    Type(Option<&'a Type>),
    /// `~t` where `t` is a map, array or group rule — the result is a
    /// *group*, to be spliced into the enclosing map or array. `[~b]` with
    /// `b = [int, int]` is `[int, int]`.
    Group(&'a Group),
    /// `~t` cannot be resolved: the name is undefined, generic, a type
    /// choice (see the open question in `draft-jod-cbor-codegen`), or
    /// something `~` does not apply to. The string explains which, and is
    /// suitable for a diagnostic.
    Unsupported(String),
}

/// How many alias or `~` links [`resolve_unwrap`] follows before giving up,
/// guarding against reference cycles. Mirrors the flatteners' `MAX_DEPTH`.
const MAX_UNWRAP_DEPTH: u8 = 8;

/// Resolve the CDDL unwrap operator `~name` against `cddl`, falling back to
/// the RFC 8610 Appendix D prelude, and return which of §3.7's two results
/// applies — see [`UnwrapTarget`].
///
/// Alias chains (`a = b`, `b = #6.1(int)`), parenthesised types and `~` of a
/// `~` are followed, bounded by [`MAX_UNWRAP_DEPTH`].
///
/// This is the single reading of `~` shared by the CBOR checker, the JSON
/// checker, the group flatteners and the code generators, so that all four
/// agree.
///
/// # Examples
///
/// ```
/// use tps_cddl::ast::{resolve_unwrap, UnwrapTarget};
/// use tps_cddl::{lex, build_cddl};
///
/// let cddl = build_cddl(lex("a = ~posix-time\nposix-time = #6.1(int)").unwrap()).unwrap();
/// assert!(matches!(resolve_unwrap(&cddl, "posix-time"), UnwrapTarget::Type(Some(_))));
/// // The prelude is consulted for names the document does not define.
/// assert!(matches!(resolve_unwrap(&cddl, "time"), UnwrapTarget::Type(Some(_))));
/// ```
pub fn resolve_unwrap<'a>(cddl: &'a Cddl, name: &str) -> UnwrapTarget<'a> {
    resolve_unwrap_at(cddl, name, 0)
}

fn resolve_unwrap_at<'a>(cddl: &'a Cddl, name: &str, depth: u8) -> UnwrapTarget<'a> {
    if depth >= MAX_UNWRAP_DEPTH {
        return UnwrapTarget::Unsupported(format!(
            "`~{name}` exceeds the {MAX_UNWRAP_DEPTH}-link unwrap resolution limit (reference cycle?)"
        ));
    }

    // The document wins over the prelude, so a schema may define its own
    // `time`; only names the document leaves undefined fall through to
    // Appendix D. The prelude contains no `~`, so this never re-enters.
    let mut rules: Vec<&'a Rule> = cddl.rules.iter().filter(|r| r.name == name).collect();
    if rules.is_empty() {
        rules = crate::validator::prelude_ast()
            .rules
            .iter()
            .filter(|r| r.name == name)
            .collect();
    }

    let rule = match rules.len() {
        0 => {
            return UnwrapTarget::Unsupported(format!("`~{name}`: `{name}` is not defined"));
        }
        1 => rules[0],
        n => {
            return UnwrapTarget::Unsupported(format!(
                "`~{name}`: `{name}` has {n} definitions (`/=` or `//=` extension); \
                 RFC 8610 §3.7 unwraps a single map, array or tag"
            ));
        }
    };

    if rule.generic_parm.is_some() {
        return UnwrapTarget::Unsupported(format!(
            "`~{name}`: unwrapping a generic rule is not supported"
        ));
    }

    match &rule.body {
        // A group rule is already a group; unwrapping it is a no-op.
        RuleBody::Group(ge) => match &ge.entry {
            GrpEntBody::InlineGroup(g) => UnwrapTarget::Group(g),
            _ => UnwrapTarget::Unsupported(format!(
                "`~{name}`: `{name}` is a group entry, not a map, array or tag"
            )),
        },
        RuleBody::Type(ty) => resolve_unwrap_type(cddl, name, ty, depth),
    }
}

fn resolve_unwrap_type<'a>(
    cddl: &'a Cddl,
    name: &str,
    ty: &'a Type,
    depth: u8,
) -> UnwrapTarget<'a> {
    if ty.choices.len() != 1 {
        return UnwrapTarget::Unsupported(format!(
            "`~{name}`: `{name}` is a type choice; RFC 8610 §3.7 unwraps a single \
             map, array or tag"
        ));
    }
    let t1 = &ty.choices[0];
    if t1.constraint.is_some() {
        return UnwrapTarget::Unsupported(format!(
            "`~{name}`: `{name}` carries a range or control constraint"
        ));
    }
    match &t1.base {
        Type2::Tagged { inner, .. } => UnwrapTarget::Type(Some(inner)),
        // `#6` / `#6.N` without a content type: the unwrap is "any".
        Type2::MajorType { major: 6, .. } => UnwrapTarget::Type(None),
        Type2::Map(g) | Type2::Array(g) => UnwrapTarget::Group(g),
        Type2::ParenType(inner) => resolve_unwrap_type(cddl, name, inner, depth + 1),
        Type2::Typename {
            name: alias,
            args: None,
            ..
        } => resolve_unwrap_at(cddl, alias, depth + 1),
        // `~b` where `b = ~c`: unwrap `c`, then unwrap that result again.
        Type2::Unwrap {
            name: alias,
            args: None,
            ..
        } => match resolve_unwrap_at(cddl, alias, depth + 1) {
            UnwrapTarget::Type(Some(inner)) => resolve_unwrap_type(cddl, alias, inner, depth + 1),
            other => other,
        },
        other => UnwrapTarget::Unsupported(format!(
            "`~{name}`: `{name}` is {}, which RFC 8610 §3.7 does not unwrap",
            unwrap_target_description(other)
        )),
    }
}

/// Short phrase naming a `type2` that `~` cannot be applied to, for use in
/// the [`UnwrapTarget::Unsupported`] message.
fn unwrap_target_description(t2: &Type2) -> &'static str {
    match t2 {
        Type2::Value(_) => "a literal value",
        Type2::Typename { .. } => "a generic instantiation",
        Type2::Unwrap { .. } => "a generic unwrap instantiation",
        Type2::EnumGroup(_) | Type2::EnumRef { .. } => "an enumeration",
        Type2::MajorType { .. } => "a major type other than 6",
        Type2::Any(_) => "`any`",
        _ => "not a map, array or tag",
    }
}

// ─── Generic instantiation ────────────────────────────────────────────────

/// Bind a generic rule's parameter names to the concrete type arguments
/// supplied at an instantiation site (RFC 8610 §3.10), e.g. `pair<a,b>`
/// bound by `pair<uint,tstr>` yields `{"a": uint, "b": tstr}`.
///
/// Returns `None` when the argument count doesn't match the parameter
/// count — callers should treat this as "don't know how to bind" (Finding
/// 8 tracks diagnosing the mismatch explicitly) rather than guess a partial
/// binding.
pub fn generic_bindings(
    parm: &GenericParm,
    arg: &GenericArg,
) -> Option<std::collections::HashMap<String, Type1>> {
    if parm.params.len() != arg.args.len() {
        return None;
    }
    Some(
        parm.params
            .iter()
            .cloned()
            .zip(arg.args.iter().cloned())
            .collect(),
    )
}

/// Substitute generic parameter names with their bound argument types
/// throughout a [`Type`], per RFC 8610 §3.10. A bare `Type2::Typename`
/// reference to a bound parameter is replaced by wrapping the bound
/// [`Type1`] in a [`Type2::ParenType`], which preserves the bound type's own
/// constraints and precedence regardless of the surrounding context.
pub fn substitute_generic_type(
    ty: &Type,
    bindings: &std::collections::HashMap<String, Type1>,
) -> Type {
    Type {
        choices: ty
            .choices
            .iter()
            .map(|t1| substitute_generic_type1(t1, bindings))
            .collect(),
        span: ty.span.clone(),
    }
}

fn substitute_generic_type1(
    t1: &Type1,
    bindings: &std::collections::HashMap<String, Type1>,
) -> Type1 {
    Type1 {
        base: substitute_generic_type2(&t1.base, bindings),
        constraint: t1.constraint.as_ref().map(|c| Constraint {
            op: c.op.clone(),
            target: substitute_generic_type2(&c.target, bindings),
            span: c.span.clone(),
        }),
        span: t1.span.clone(),
    }
}

fn substitute_generic_type2(
    t2: &Type2,
    bindings: &std::collections::HashMap<String, Type1>,
) -> Type2 {
    match t2 {
        Type2::Typename {
            name,
            args: None,
            span,
        } => match bindings.get(name) {
            Some(bound) => Type2::ParenType(Box::new(Type {
                choices: vec![bound.clone()],
                span: span.clone(),
            })),
            None => t2.clone(),
        },
        // A nested generic instantiation, e.g. `Wrapped<C>` inside the body
        // of `Outer<C> = Wrapped<C>`: the outer rule's own parameter `C`
        // must be substituted throughout the inner instantiation's argument
        // list before that instantiation is matched, or the bound type is
        // silently lost and `Wrapped` sees an unresolved reference to `C`.
        Type2::Typename {
            name,
            args: Some(ga),
            span,
        } => Type2::Typename {
            name: name.clone(),
            args: Some(substitute_generic_arg(ga, bindings)),
            span: span.clone(),
        },
        Type2::ParenType(inner) => {
            Type2::ParenType(Box::new(substitute_generic_type(inner, bindings)))
        }
        Type2::Map(g) => Type2::Map(substitute_generic_group(g, bindings)),
        Type2::Array(g) => Type2::Array(substitute_generic_group(g, bindings)),
        Type2::EnumGroup(g) => Type2::EnumGroup(substitute_generic_group(g, bindings)),
        Type2::Tagged { tag, inner, span } => Type2::Tagged {
            tag: tag.clone(),
            inner: Box::new(substitute_generic_type(inner, bindings)),
            span: span.clone(),
        },
        Type2::Unwrap { name, args, span } => Type2::Unwrap {
            name: name.clone(),
            args: args.as_ref().map(|ga| substitute_generic_arg(ga, bindings)),
            span: span.clone(),
        },
        Type2::EnumRef { name, args, span } => Type2::EnumRef {
            name: name.clone(),
            args: args.as_ref().map(|ga| substitute_generic_arg(ga, bindings)),
            span: span.clone(),
        },
        _ => t2.clone(),
    }
}

/// Substitute generic parameter names throughout a use-site [`GenericArg`]
/// list, so a bound parameter passed through as an argument to a *nested*
/// generic instantiation resolves to its outer binding.
fn substitute_generic_arg(
    ga: &GenericArg,
    bindings: &std::collections::HashMap<String, Type1>,
) -> GenericArg {
    GenericArg {
        args: ga
            .args
            .iter()
            .map(|t1| substitute_generic_type1(t1, bindings))
            .collect(),
        span: ga.span.clone(),
    }
}

fn substitute_generic_group(
    g: &Group,
    bindings: &std::collections::HashMap<String, Type1>,
) -> Group {
    Group {
        choices: g
            .choices
            .iter()
            .map(|c| GrpChoice {
                entries: c
                    .entries
                    .iter()
                    .map(|e| substitute_generic_grpent(e, bindings))
                    .collect(),
                span: c.span.clone(),
            })
            .collect(),
        span: g.span.clone(),
    }
}

/// Substitute generic parameter names throughout a single [`GrpEnt`] — used
/// both for group-rule bodies (`pair<a,b> = (a, b)`) and for individual
/// entries nested inside a substituted [`Group`].
pub fn substitute_generic_grpent(
    e: &GrpEnt,
    bindings: &std::collections::HashMap<String, Type1>,
) -> GrpEnt {
    GrpEnt {
        occur: e.occur.clone(),
        key: e
            .key
            .as_ref()
            .map(|k| substitute_generic_memberkey(k, bindings)),
        entry: match &e.entry {
            GrpEntBody::Type(t) => GrpEntBody::Type(substitute_generic_type(t, bindings)),
            // Same nested-instantiation substitution gap as
            // `Type2::Typename`/`Unwrap`/`EnumRef`: a group reference's own
            // argument list must have the outer rule's bound parameters
            // substituted in too, e.g. `Outer<c> = (GroupRef<c>)`.
            GrpEntBody::GroupRef { name, args, span } => GrpEntBody::GroupRef {
                name: name.clone(),
                args: args.as_ref().map(|ga| substitute_generic_arg(ga, bindings)),
                span: span.clone(),
            },
            GrpEntBody::InlineGroup(g) => {
                GrpEntBody::InlineGroup(substitute_generic_group(g, bindings))
            }
        },
        span: e.span.clone(),
    }
}

fn substitute_generic_memberkey(
    k: &MemberKey,
    bindings: &std::collections::HashMap<String, Type1>,
) -> MemberKey {
    match k {
        MemberKey::Type { key, cut, span } => MemberKey::Type {
            key: Box::new(substitute_generic_type1(key, bindings)),
            cut: *cut,
            span: span.clone(),
        },
        other => other.clone(),
    }
}

#[cfg(test)]
mod offset_to_line_col_tests {
    use super::offset_to_line_col;

    #[test]
    fn offset_zero_is_line_one_col_one() {
        assert_eq!(offset_to_line_col("abc\ndef", 0), (1, 1));
    }

    #[test]
    fn offset_at_newline_is_end_of_that_line() {
        // "ab\ncd" - offset 2 is the '\n' itself, still on line 1.
        assert_eq!(offset_to_line_col("ab\ncd", 2), (1, 3));
    }

    #[test]
    fn offset_just_after_newline_starts_next_line() {
        assert_eq!(offset_to_line_col("ab\ncd", 3), (2, 1));
    }

    #[test]
    fn offset_at_end_of_source() {
        assert_eq!(offset_to_line_col("abc", 3), (1, 4));
    }

    #[test]
    fn offset_past_end_is_clamped() {
        assert_eq!(offset_to_line_col("abc", 100), offset_to_line_col("abc", 3));
    }

    #[test]
    fn empty_source_is_line_one_col_one() {
        assert_eq!(offset_to_line_col("", 0), (1, 1));
    }

    #[test]
    fn multiple_newlines() {
        assert_eq!(offset_to_line_col("a\nb\nc", 4), (3, 1));
    }
}
