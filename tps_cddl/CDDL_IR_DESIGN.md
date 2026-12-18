# CDDL IR — Design Document

**Status:** Under implementation. §14 Phases 1, 2 and 3 are built and their gates
met. Phase 4 has delivered its report (`S1_DISCRIMINABILITY.md`) but not its
passes, and stops there: §12's questions for the CDDL working group remain open,
and O5 cannot be emitted without answering S1. Phases 5–7 are not started.
**Scope:** `tps_cddl` — a resolved, optimizable intermediate representation (IR)
between the CDDL AST and the crate's four consumers (validator, CBOR checker,
JSON checker, encoder/decoder code generators).
**Companion documents:** `DESIGN.md` (current architecture), `PLAN.md` (phases 1–9),
`MODULES.md` (CDDL modules).

---

## 1. Overview

`tps_cddl` today parses CDDL into a faithful *concrete* syntax tree (`ast::Cddl`)
and hands that tree directly to five independent consumers. Each consumer
re-derives, at match time or emit time, the same facts about the schema: what a
name refers to, what a generic instantiation expands to, what a spliced group
contains, whether a type needs a borrow lifetime, and which CBOR major types a
type can present as.

This document proposes adding a **resolved IR** and an optimizer over it. The
AST stays exactly as it is — faithful to source, span-carrying, the right input
for syntax highlighting, formatting, and the `tree-sitter-cddl` tooling. The IR
becomes the single resolved artifact that all semantic consumers read.

Two outcomes are targeted:

1. **Better generated code.** Smaller and faster decoders/encoders, and far
   fewer schemas rejected as "unsupported".
2. **A specifiable artifact.** The IR is to be documented, at the end of
   implementation, in enough detail to stand as an Informational RFC describing
   a compilation target for CDDL. Section 13 states what that goal requires of
   the design *now*.

A third, less obvious outcome: several of the questions below cannot be settled
by implementation at all. They are gaps or under-determinations in RFC 8610
itself, and they need a determination from the IETF CBOR Working Group. Those
are collected in Section 12, which is the section to read if you only read one.

---

## 2. Goals and non-goals

### Goals

| # | Goal | Measure |
|---|---|---|
| G1 | One resolved representation shared by all semantic consumers | `validator`, `cbor_check`, `json_check`, `gen_decoder`, `gen_encoder` read IR, not AST |
| G2 | Eliminate the `RuleKind::Unsupported` cliff | Count of `// TODO: unsupported` emissions on a corpus of real schemas (COSE, CWT, EAT, TPS Client API) → 0 for schemas without control operators we explicitly scope out |
| G3 | Reduce generated code size | `.text` size of a cross-compiled generated decoder vs. current output, measured on `thumbv7em-none-eabi` |
| G4 | Replace depth-clamped approximations with real analyses | `MAX_DEPTH = 8` in `flatten_*_alternatives` and `MAX_MATCH_DEPTH` fallbacks removed or justified on their own terms |
| G5 | Exact, not approximate, representation decisions | `rule_needs_lifetime` becomes a fixpoint computed once, not a per-field traversal that returns `false` on cycles |
| G6 | A serializable IR | Precompiled schema tables placeable in flash for `no_std` targets |
| G7 | An IR description publishable as an Informational RFC | See Section 13 |

### Non-goals

- **Not** a replacement for the AST. Source-faithful tooling keeps using it.
- **Not** a new CDDL dialect. The IR expresses RFC 8610 + 9165 + 9682 semantics;
  it does not extend the language.
- **Not** a general CBOR optimizer. Scope is schema compilation.
- **Not** `.abnf` / `.abnfb` / `.regexp` enforcement. These embed foreign
  grammars; see Section 12, S7, and Section 16.

---

## 3. Evidence from the current implementation

These are observations from the code as it stands, not criticisms of it — the
crate was built consumer-by-consumer through `PLAN.md` phases 1–9, and the
shared structure simply never had a reason to exist until codegen quality became
the objective.

**Name resolution is a linear scan, repeated.** The idiom
`cddl.rules.iter().find(|r| r.name == name)` appears in `gen_common::collect_deps`,
`gen_common::cborseq_shape`, `gen_common::rule_needs_lifetime_inner`,
`ast::group_arms`, and `cbor_check::match_rule_name`. Cost is O(rules) per
reference, re-paid on every encounter, including inside the match loop.

**Group resolution is recomputed per match and clamped.**
`ast::resolve_map_group` / `resolve_array_group` clone entry vectors on every
invocation and are called from `try_match_map_choice` once per group choice per
map instance. Termination is by `const MAX_GROUP_DEPTH: u8 = 8` rather than by
cycle detection, so a legal schema nested more than eight group-inclusions deep
is silently under-constrained rather than diagnosed. (These were the flatteners,
and the clamp was `MAX_DEPTH`; the cross-product clamp `MAX_ALTERNATIVES = 64`
went with the flattening — a `GroupNode` tree holds the arms without multiplying
them out. See `CBOR_CHECK_DEFECTS.md` D6.)

**Generics are substituted at match time.** `ast::generic_bindings` plus the
`substitute_generic_*` family deep-clone AST subtrees each time an instantiation
is encountered, rather than once per distinct instantiation.

**First-set analysis exists, informally.** `gen_common::type2_major_key` returns
strings — `"unsigned"`, `"text"`, `"tag"`, `"unknown"` — and is used only to
detect union choices that would emit duplicate match arms. This is a partial,
stringly-typed version of exactly the analysis the optimizer needs, which is
evidence the analysis is the right one, not that the function is wrong.

**Classification is shallow surface-syntax matching.** `gen_common::classify`
returns `RuleKind::Unsupported` for: generic rules; group rules; any rule whose
type carries a *any* constraint; array groups with more than one `//` choice; and
heterogeneous array groups containing `*`. Each of these is dissolved by a
lowering pass — monomorphization, group splicing, constraint lowering,
determinization respectively. The nine `// TODO: unsupported` sites in each
generator are therefore not a measure of effort not yet spent on the generators;
they are a measure of the generators being handed unresolved syntax.

**Map matching is greedy, and `cut` is not consulted.**
`cbor_check::try_match_map_choice` walks entries outer, pairs inner, with a
`consumed: Vec<bool>` bitmap, claiming the first unclaimed key that matches. It
never backtracks. `MemberKey::Type` carries a `cut: bool` field, and `grep` finds
no read of `cut` anywhere in `cbor_check.rs`; its role is approximated by the
`has_wildcard` heuristic. Section 12, S2 explains why this is a specification
question and not just a bug to fix.

**Prelude typing loses information.** `gen_common::prelude_rust_type` maps
`biguint`/`bignint`/`bigint` to `i64`. Per RFC 8610 Appendix D these are
tag-wrapped byte strings (`biguint = #6.2(bstr)`), so neither the Rust type nor
the decode path is correct for values outside `i64`. This is an implementation
defect that an IR with real prelude nodes makes structurally impossible, and it
is recorded here so the migration does not preserve it.

---

## 4. Why an IR, and not an optimized AST

Rewriting the AST in place was considered and rejected.

| Approach | Problem |
|---|---|
| Optimize `ast::Cddl` in place | The AST's job is source fidelity. Monomorphization, splicing, and inlining destroy the 1:1 node↔source relationship that `tps_cbor_tui`, `tps_cbor_ide`, and the formatter depend on. Spans become many-to-one. |
| Add resolved fields to AST nodes | Every node grows `Option<Resolved…>` fields that are `None` for the tooling consumers and `Some` for the semantic ones, and nothing in the type system says which invariant holds where. |
| Separate IR | AST stays source-faithful. IR carries resolution, is free to be non-isomorphic to source, and can be arena-allocated and serialized. Provenance is an explicit many-to-one map rather than an implicit one. |

The decisive argument is normative, and it comes from RFC 8610 Appendix C
(which is marked normative) on the `rule` production:

> A rule defines a name for a type expression (production "type") or for a group
> expression (production "grpent"), with the intention that **the semantics does
> not change when the name is replaced by its (parenthesized if needed)
> definition.**

That sentence licenses inlining, splicing, and monomorphization as
semantics-preserving transformations. It is the warrant for the whole optimizer.
It also means the optimizer's output is not a different schema — it is the same
schema with names substituted, which is precisely what an IR should be and
precisely what an AST should not be.

---

## 5. Normative grounding

Passes must be justified against the standard, not against intuition. The
relevant normative statements, all from RFC 8610 Appendix C unless noted:

| Construct | Normative semantics | Consequence for the IR |
|---|---|---|
| Rule order | Significant only for (1) root rule = first rule, (2) order of `/=` and `//=` contributions | Rule set is an unordered map plus an ordered choice list per extended name |
| `/=`, `//=` | "could be replaced by collecting all the right-hand sides and creating a single rule with a type choice or group choice built from the right-hand sides in the order of the rules given" | Extension collection is a mandatory, explicitly-licensed lowering pass |
| Name substitution | "the semantics does not change when the name is replaced by its definition" | Inlining and splicing are sound |
| Type choice `/` | "The choice matches a data item if the data item matches any one of the types given in the choice. The choice uses PEG semantics as discussed in Appendix A: **the first choice that matches wins**" | Choice is *ordered*, so the match result is unambiguous; determinization is a valid optimization when choices are provably disjoint, and backtracking is the conformant fallback |
| Group choice `//` | "matches any sequence of key/value pairs that matches any of the choices given (again using PEG semantics)" | Same as above, at group level |
| Map `{ }` | "matches a valid CBOR map **the key/value pairs of which can be ordered in such a way that** the resulting sequence matches the group expression" | Normatively an *existential over orderings* — a search, not a greedy scan. See S2. |
| Array `[ ]` | "matches a CBOR array the elements of which — when taken as values and complemented by a wildcard key each — match the group" | Array matching is sequence matching over the group |
| Occurrence | "acts as a (possibly infinite) group choice that contains choices with the group repeated each of the occurrences times" | Occurrence is sugar for a group choice — but the *order* of that choice list is not stated. See S3. |
| Enumeration `&` | "matches any value that is within the set of values that the values of the group given can take" | Set semantics here, unlike `/` and `//` |
| Range `..`/`...` | Operands "stand for either two integer values or two floating-point values" | Range is a scalar interval node, statically checkable |
| Cut `^` / `:` | "A key value matches its key type if the key value is a member of the key type, **unless a cut preceding it in the group applies**" (§3.5.4) | Cut is a property of the *group*, not of a single entry — it constrains later entries |
| Kind (type vs group) | "whether the name defined by a rule stands for a type or a group isn't always determined by syntax alone … this semantic processing may need to span several levels of rule definitions before a determination can be made" | Kind inference is a required analysis with **no normative algorithm given**. See S6. |
| Computed literals | "targets and controllers are types. The resulting type is therefore formally a function of the elements of the cross-product of the two types. **Not all tools may be able to work with non-unique targets or controllers.**" (RFC 9165 §2) | The standard already anticipates tool-specific limits here. See S7. |
| Non-literal head numbers | `head-number = uint / ("<" type ">")` (RFC 9682 §3.2) | A tag discriminator may be a *range*, not a value — jump tables must degrade to range tests. See S5. |

Two of these — PEG-ordered choice, and name-substitution equivalence — are
better news for this project than expected. Ordered choice means CDDL matching
has a *unique* answer even when multiple alternatives would match, so
determinization is an optimization rather than a semantic change, and a
backtracking fallback is exactly conformant rather than a compromise.

---

## 6. Architecture

```
Source text
    │
    ▼
lexer::lex()                    — pest PEG, unchanged
    │
    ▼
parser::build_cddl()  →  ast::Cddl        [source-faithful, spans, unresolved]
    │                         │
    │                         └──────────→  formatter, highlighter, tree-sitter,
    │                                       tps_cbor_ide / tps_cbor_tui display
    ▼
ir::lower()           →  ir::Schema       [resolved, arena, provenance]
    │
    ▼
ir::analyse()         →  ir::Schema + Facts   [SCCs, first sets, kinds, layout]
    │
    ▼
ir::optimise()        →  ir::Schema'      [folded, determinized, hash-consed]
    │
    ├──────────────────→  ir::interp       — table-driven CBOR/JSON checking
    ├──────────────────→  gen_decoder
    ├──────────────────→  gen_encoder
    └──────────────────→  ir::serialise    — precompiled tables for no_std
```

`validator::validate` keeps operating on the AST for purely syntactic
diagnostics (unknown control operator, unused rule, duplicate definition), and
gains an IR-based second stage for diagnostics that need resolution
(non-discriminable choice, non-terminating generic, unsatisfiable intersection).

---

## 7. IR design

### 7.1 Arena and identifiers

```rust
pub struct Schema {
    nodes:    Vec<Node>,              // indexed by NodeId
    rules:    IndexMap<Symbol, RuleDef>,
    strings:  StringArena,            // interned text/bytes literals
    symbols:  SymbolArena,            // interned identifiers
    prov:     ProvenanceTable,        // NodeId -> [Span]
    root:     Option<RuleId>,
    facts:    Facts,                  // analysis results, see 7.4
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct NodeId(u32);
pub struct RuleId(u32);
pub struct Symbol(u32);
```

Flat arena, `u32` indices, no `Box`, no `String` inside nodes. Three
consequences: name lookup becomes a hash probe instead of a `Vec` scan;
structural equality becomes `NodeId` equality after hash-consing; and the whole
structure is position-independent, so it serializes by `memcpy` and can be
placed in flash.

### 7.2 Node taxonomy

The AST's `Type`/`Type1`/`Type2`/`Group`/`GrpChoice`/`GrpEnt`/`MemberKey`
hierarchy mirrors the ABNF. The IR replaces it with nodes that mirror *matching
behaviour*. The grammar's layering (a `Type1` that happens to have no
constraint, a `Type` that happens to have one choice, a `ParenType` that exists
only for precedence) carries no semantic weight and is collapsed at lowering.

```rust
pub enum Node {
    // ── What the data item is ──
    Any,                                          // `#`
    Major { major: u8, ai: HeadSel },              // `#M`, `#M.ai`
    Lit(LitId),                                    // a specific value
    Range { lo: NodeId, hi: NodeId, inclusive: bool },
    Tag { number: HeadSel, inner: NodeId },        // `#6.N( type )`

    // ── Composition ──
    Choice { arms: Box<[NodeId]> },                // PEG-ordered, per Appendix C
    Map(GroupId),
    Array(GroupId),

    // ── Constraints ──
    Control { op: CtlOp, target: NodeId, controller: NodeId },

    // ── Reference ──
    Ref(RuleId),

    // ── Scaffolding: emitted during lowering, gone once it completes ──
    Enum(GroupId),                                 // `&`,  rewritten by L5
    Unwrap { rule: RuleId, args: Box<[NodeId]> },  // `~` in a type position, resolved by L5
    Inst { rule: RuleId, args: Box<[NodeId]> },    // `name<args>`, removed by L4
    Param(u16),                                    // generic parameter, removed by L4
    Unresolved(Symbol),                            // a name that resolved to nothing
}

pub enum HeadSel {
    Absent,                         // `#6(...)` or `#7`
    Exact(u64),
    Range(u64, u64),
    Set(Box<[HeadSel]>),
    Dynamic(NodeId),                // RFC 9165 non-literal head number
}
```

Groups are separate from types, because the standard treats them separately and
because kind inference (S6) must be able to say which a rule is:

```rust
pub struct Group      { choices: Box<[ChoiceId]> }   // `//`, PEG-ordered
pub struct GroupChoice { entries: Box<[Entry]> }

pub struct Entry {
    occur: Occur,                   // Exactly-once is the identity, not an Option
    key:   Key,
    body:  EntryBody,
    cut:   bool,                    // materialized, see S2
    prov:  ProvId,
}

pub enum EntryBody {
    Value(NodeId),                  // array element, or a member's value
    Group(GroupId),                 // a sub-group, matched `occur` times
    Include { rule: RuleId, args: Box<[NodeId]>, unwrap: bool },  // removed by L5
}

pub enum Key {
    None,                           // array element / group inclusion
    Lit(LitId),                     // bareword or literal key
    Type(NodeId),                   // type-valued key, e.g. `tstr => …`
}

pub struct Occur { lo: u64, hi: Option<u64> }
```

`unwrap` on an `Include` is a syntactic flag, not a commitment to a result. RFC
8610 §3.7's `~` is **two-valued**, and which value it takes depends on what is
being unwrapped, not on where it is written: `~` of a map or an array rule yields
a *group*, so the entry stays an inclusion, while `~` of a *tag* rule yields the
tagged *type*, so L5 rewrites the entry to an `EntryBody::Value`. Either result
is reachable from either syntactic position, which is why resolution belongs to
L5 and not to the lowering of the entry:

```cddl
a = [~b, bstr]   ; `b = [int, tstr]` — a group, spliced: `[int, tstr, bstr]`
c = [~d]         ; `d = #6.1(int)`   — a type, so this is `[int]`
e = {1 => ~time} ; the prelude's `time = #6.1(number)`, so the value is a number
```

`Node::Unwrap` is the same operator reached from a type position, and L5 resolves
it the same way. A group result has no meaning there, there being no enclosing
map or array to splice into, so that case is the one L5 reports.

Deliberate differences from the AST:

- **`Occur` is total, not `Option<Occur>`.** Absent occurrence is `{lo:1, hi:1}`.
  This makes repetition arithmetic uniform. It also removed the
  `occur_allows_zero` / `promote_optional` dance the AST flatteners used to need,
  which `ast.rs` has since dropped too, that dance having been
  `CBOR_CHECK_DEFECTS.md` D12.
- **`cut` is materialized on every entry.** Per §3.5.4 cut is a group-level
  property propagated from earlier entries; lowering computes the effective cut
  for each entry once, rather than leaving every consumer to re-derive it (which,
  today, none of them do).
- **Scaffolding is in the type, and its absence is checkable.** `Inst`, `Param`,
  `Enum`, `Unwrap`, `Include` are shapes lowering produces and later lowering
  passes consume. Rather than modelling "lowered" as a separate type, the IR
  keeps one type and makes `Schema::validate(Strictness::Lowered)` assert that
  none of them remains *reachable*. Reachability is the operative word: pass L4
  substitutes into copies and leaves the generic template intact so diagnostics
  can still name it, so a template's body legitimately still holds `Param`
  forever. The same gate excuses nodes orphaned by an in-place rewrite, which
  keeps dead-node elimination an optimization rather than a correctness
  prerequisite.

#### 7.2.1 Where the implementation departed from the first sketch

Five differences from this document's first draft, each recorded with its
reason, because the same forces will act on anyone implementing from the §13
specification.

- **No `Prim` variant.** The sketch had `Prim(Prim)` for `uint`/`tstr`/`bool`
  and the rest. There is no such thing: RFC 8610 Appendix D defines every one
  of those names *in CDDL*, in terms of major types — `uint = #0`,
  `tstr = #3`, `biguint = #6.2(bstr)`, `float16 = #7.25`. A `Prim` enum would
  be a second, hand-maintained copy of Appendix D, and the existing generator
  backend shows what that costs: `gen_common.rs` maps `biguint` to `i64`, which
  silently truncates a bignum. Pass L6 instead lowers the prelude text through
  the ordinary path, so `biguint` is a tagged byte string because Appendix D
  says so, and `ir_lowering.rs` pins that.
- **One `Control` node, not seven.** The sketch had `Size`, `Bits`, `Within`,
  `And`, `Cmp`, `Embedded`, and `Opaque`. Control operators are an IANA
  registry (RFC 9165 §5) that grows without this crate changing, so a taxonomy
  with one variant per operator makes an unknown operator unrepresentable and
  forces the `Opaque` escape hatch — at which point there are two code paths
  for the same syntax. `Control { op: CtlOp, target, controller }` is uniform,
  and `CtlOp::Other(Symbol)` carries an unrecognized-but-registered operator
  through lowering and serialization by name. Which operators a conforming
  tool must *act* on is S7; representing all of them is free.
- **`EntryBody::Group` is permanent, not scaffolding.** The sketch had L5
  flatten nested groups unconditionally. It cannot: RFC 8610 §3.2 makes an
  occurrence indicator modify "the group given to its right ... a certain
  number of times", so `* ( a, b )` admits `a, b, a, b` but not `a, a, b`,
  while the flattened `* a, * b` admits both. L5 therefore flattens only where
  the occurrence is exactly once and no cut crosses the boundary; general
  flattening is an optimization conditioned on an analysis, not a lowering
  step. Nesting is also what makes a recursive group rule representable at
  all.
- **Match plans are not node fields.** The sketch put `dispatch: Dispatch` on
  `Choice`, `index: KeyIndex` on `Map`, and `plan: SeqPlan` on `Array`. They
  are outputs of O3 and O5–O7, which run after lowering, and burying them in
  the node would mean two structurally identical maps with different plans are
  unequal — defeating hash-consing (O9) and making the golden serialized form
  depend on which optimizations ran. They belong in a side table keyed by
  handle, like `Facts`, so that lowering's output is canonical and diffable.
- **`Node::Unresolved` is defined but never emitted.** RFC 8610 §3.9 says an
  unplugged socket is legal and that with no definition "there is no way to
  match the socket", so lowering turns *any* unresolved name into a declared
  socket rule with an empty body — which matches nothing — plus an error
  diagnostic for the names that are not spelled as sockets. Narrowing the
  language rather than widening it means a schema with a typo still lowers to
  something a validator can check and report against. The variant is kept
  because a future frontend (module resolution across a partial document)
  may need it, and `validate` already rejects it in a lowered schema.

### 7.3 Provenance

Lowering is many-to-one: one IR node may arise from several source spans
(monomorphization duplicates, extension collection merges, inlining splices).
Diagnostics are a shipped feature of this crate — `CborSpan`, `TraceEvent`,
`check_cbor_traced`, and the TUI's jump-to-offset — so provenance cannot be an
afterthought.

```rust
pub struct ProvenanceTable {
    spans:  Vec<Span>,
    ranges: Vec<Range<u32>>,         // NodeId -> slice of `spans`
    paths:  Vec<InstantiationPath>,  // "via Foo<uint> at 12:4, via Bar at 3:1"
}
```

Every node carries at least one span, and nodes created by instantiation or
inlining carry an `InstantiationPath` so a mismatch inside a monomorphized
`Foo<uint>` reports both the definition site and the instantiation site. This is
a hard requirement on lowering: **a pass may not create a node without
provenance.** Enforced by making the arena's insert function require it.

### 7.4 Facts

Analysis results live beside the nodes, not inside them, so optimization passes
can invalidate them wholesale rather than maintaining them incrementally.

```rust
pub struct Facts {
    major:      Vec<MajorSet>,       // NodeId -> possible CBOR major types
    first:      Vec<FirstSet>,       // NodeId -> refined discriminator
    sccs:       Vec<SccId>,          // RuleId -> SCC
    recursive:  BitSet,              // RuleId -> participates in a cycle
    kind:       Vec<Kind>,           // RuleId -> Type | Group | Either
    layout:     Vec<Layout>,         // RuleId -> borrow/own, nullable, repr
    nullable:   BitSet,
    size_hint:  Vec<SizeHint>,       // for inline-vs-outline costing
}

/// 8-bit set over CBOR major types 0..7.
#[derive(Copy, Clone)]
pub struct MajorSet(u8);

/// Refinement of `MajorSet` with whatever further discrimination is available.
pub enum FirstSet {
    Majors(MajorSet),
    Ints   { ranges: Box<[(i128, i128)]> },
    Texts  { exact: Box<[StrId]>, open: bool },
    Bytes  { exact: Box<[StrId]>, open: bool },
    Tags   { sel: TagSel, inner: Box<FirstSet> },
    Simple { values: Box<[u8]> },
    Any,
}
```

`MajorSet` as a `u8` bitset is what makes disjointness testing a single `&`.
`FirstSet` is the generalization of today's `type2_major_key`, with the string
keys replaced by a lattice that supports intersection and emptiness tests.

### 7.5 Versioning and serialization

Because the IR is intended to be publishable (Section 13) and loadable from
flash (G6), it needs a stable external form from the start:

- A versioned header: magic, IR version, RFC profile flags (`rfc9165`,
  `rfc9682`, modules), endianness, pointer-free guarantee.
- Node encoding in CBOR, using `tps_minicbor`, with a CDDL schema for the IR
  itself — the IR described in CDDL is a pleasing and genuinely useful artifact
  for the eventual RFC, and it gives us a self-hosting test.
- Provenance in a *separate*, optional section, so an embedded target can load
  the matcher tables without the span and path data.

**As built, this is two formats, and only the first exists yet.** `ir::serialise`
is the *compiler's* interchange form: a hand-written versioned little-endian
encoding of a whole `Schema`, arenas and provenance included, whose round trip
is the identity. It exists to make lowering testable as a unit and to let a
golden file pin the output of a pass, and it is deliberately not the flash form
above — the entry record is still changing as the optimizer is written, and a
stable external schema for an unstable internal one is a liability. It is
hand-rolled rather than derived because the IR is already index-addressed, so
there is no traversal or relocation to generate, and because `tps_cddl`'s
embedded consumers should not inherit a serialization dependency.

The zero-copy flash form, its CBOR encoding, and the CDDL schema describing the
IR in CDDL are deliverables of the specification phase, once the node and entry
records have stopped moving. Determinism is already a requirement of the
interchange form for the same reason it will be of the flash form: name
bindings are written in symbol order rather than hash-map order, because a
format whose bytes depend on insertion history cannot be used for a golden
file.

---

## 8. Lowering passes (AST → IR)

All sound, all mandatory, none optional. Ordered; each depends on its
predecessors.

| ID | Pass | What it does | Replaces |
|---|---|---|---|
| **L1** | Interning | Identifiers → `Symbol`, literals → `LitId`/`StrId`, rules → `IndexMap<Symbol, RuleId>` | every `rules.iter().find(…)` |
| **L2** | Extension collection | Merge all `/=` contributions per name into one ordered `Choice`; all `//=` into one ordered group *choice* (§3.9) | `ast::group_arms`'s per-match accumulation |
| **L3** | Kind inference | Decide Type vs Group per rule by fixpoint over the reference graph (S6) | the `GrpEntBody::Type`-with-bare-typename guesswork in `ast::resolve_group` |
| **L4** | Monomorphization | Expand each distinct generic instantiation once, memoized on `(RuleId, [NodeId])`; detect non-terminating instantiation (S8) | `substitute_generic_*` at match time |
| **L5** | Group splicing | Resolve group inclusions, `~` unwrapping and `&` enumerations to a fixpoint, using L3 kinds and A1 SCCs for termination. `~` is resolved to whichever of §3.7's two results its target gives — a group to splice, or the type inside a tag — in an entry and in a type position alike. Flattens a spliced sub-group only where the occurrence is exactly once and no cut crosses the boundary | `resolve_map_group` / `resolve_array_group` and `MAX_GROUP_DEPTH = 8` |
| **L6** | Prelude lowering | Lower the RFC 8610 Appendix D prelude *as CDDL*, through L1–L5, into the same arenas as the user's document | `is_prelude` string comparison, `prelude_rust_type`'s lossy `i64` |
| **L7** | Shape normalization | Collapse `Type`/`Type1`/`Type2`/`ParenType` layering; `Occur` made total; `cut` materialized per entry | the surface-syntax shape that defeats `classify` |

L5 depends on A1 (SCC analysis) for its termination condition, so in practice A1
runs between L4 and L5. The pass list is presented as two phases for exposition;
the driver interleaves them.

L6 is listed after L5 but is better understood as running *first*, on a
different input: the prelude is ordinary CDDL text (Appendix D is written that
way) and is lowered through the same passes into the same arenas before the
user's rules are collected, so a user rule referring to `tstr` resolves to a
prelude rule by the ordinary name-lookup path. Nothing downstream needs to know
which document a rule came from, except provenance, which marks prelude rules
with `ProvOrigin::Prelude` so a diagnostic never points at a byte offset in
text the author never wrote.

Lowering is **total**: it always returns a schema, recording every problem as a
diagnostic. A schema compiler that refuses to produce output cannot drive an
editor, and the IR is the substrate for the validator and the language server
as well as the generators. Totality is what makes the self-check deployable as
a debug assertion between every pass, which is in turn what caught the four
pass-ordering mistakes made while writing L3–L5.

RFC 8610 §3.1 makes "the first rule" the entry point without saying what to do
when that rule is a generic template. A template has no instances, so lowering
nominates the first rule that takes no parameters; a document of nothing but
templates has no entry point, which is the answer RFC 9682 §3.1 already gives
for a document with no rules. This is a gap in the text rather than a question
worth the WG's time, because the alternatives are not observably different on
any schema anyone would write.

---

## 9. Analysis passes

| ID | Pass | Produces | Used by |
|---|---|---|---|
| **A1** | Reference-graph SCCs (Tarjan) | `Facts::sccs`, `Facts::recursive` | L5 termination, O7 inlining, backend function emission |
| **A2** | Major-type sets | `Facts::major` | O5 disjointness |
| **A3** | First-set refinement | `Facts::first` | O5, O6 key indexing |
| **A4** | Nullability / emptiness | `Facts::nullable`, unsatisfiable-node detection | diagnostics, O4 dead-branch elimination |
| **A5** | Layout fixpoint | `Facts::layout` — borrow vs own, `Option<T>` vs `.default`, lifetime need | both generators |
| **A6** | Size estimation | `Facts::size_hint` | O7 inline-vs-outline costing |

A5 is the exact replacement for `gen_common::rule_needs_lifetime`. Today that
function does a full graph traversal per field and returns `false` on a cycle —
an approximation that is unsound in the conservative direction for recursive
borrowing schemas. As a fixpoint over SCCs it is computed once and is exact.

---

## 10. Optimization passes

| ID | Pass | Effect | Risk |
|---|---|---|---|
| **O1** | Constant folding | `.plus`, `.cat`, `.det` evaluated at compile time; ranges normalized; `.size` → `SizeBounds`; `.bits` → `BitMask` | Low |
| **O2** | Choice flattening & dedup | Nested `/` collapsed, structurally identical arms removed, singleton choices unwrapped | Low |
| **O3** | Constraint lowering | `.lt`/`.le`/`.gt`/`.ge`/`.eq`/`.ne` → `Cmp`; `.within`/`.and` → lattice intersection where decidable | Moderate (S9) |
| **O4** | Dead-branch elimination | `.feature`-disabled arms removed anywhere, not just top-level unions; unsatisfiable nodes pruned | Low |
| **O5** | Choice determinization | Partition arms by `FirstSet`; disjoint → `Dispatch::OnMajor` / `OnTag` / `OnValue` jump table; overlapping → `Dispatch::Ordered` plus a diagnostic naming the overlap | Moderate (S1) |
| **O6** | Map key indexing | Int keys → dense or sparse jump table; small text-key sets → perfect hash, or length + first-byte prefilter; `cut` decides fatal-on-miss vs. skip | Moderate (S2) |
| **O7** | Sequence planning | Occurrence patterns → `SeqPlan`: fixed-arity tuple, homogeneous loop, or compiled NFA/DFA for heterogeneous `*` | Moderate (S3) |
| **O8** | Inline vs outline | Non-recursive, small, single-use → inline; shared subtrees → one outlined function | Low |
| **O9** | Hash-consing | Structurally identical subtrees share one `NodeId` and one emitted function | Low |
| **O10** | Layout selection | Apply A5: borrow where the input outlives the value, own where not; `.default` folded into the field rather than `Option<T>` | Low |

O8 and O9 together are the direct answer to `CLAUDE.md`'s instruction that
codegen "should aim to optimize for code size". COSE-, CWT- and EAT-shaped
schemas repeat `bstr .cbor X` and header-map subtrees many times; today each
occurrence emits its own code.

`Dispatch` deserves spelling out, because it is the main code-shape decision:

```rust
pub enum Dispatch {
    Ordered,                                   // conformant fallback: try arms in order
    OnMajor { table: [Option<u8>; 8] },        // index by CBOR major type
    OnTag   { arms: Box<[(TagSel, u8)]> },
    OnValue { arms: Box<[(LitId, u8)]> },
    OnKey   { index: KeyIndex },               // for map-shaped arms
}
```

`Dispatch::Ordered` is not a failure mode — it is what RFC 8610's PEG semantics
require, and it must remain available for schemas that are genuinely not
discriminable. The optimizer's job is to prove when it can be replaced, and to
*tell the user* when it cannot.

---

## 11. Backends

| Backend | Reads | Notes |
|---|---|---|
| `ir::interp` | IR + Facts | Table-driven replacement for `cbor_check` / `json_check`. The table-driven form is also the shippable `no_std` validator: schema as data, one matcher. |
| `gen_decoder` | IR + Facts | Emits `tps_minicbor`-based decoders. `Dispatch` becomes `match` on `Item` discriminant; `KeyIndex` becomes `match` on key; `SeqPlan` becomes loop or tuple destructure. |
| `gen_encoder` | IR + Facts | Symmetric. Encoding-profile choices (definite vs indefinite length, int width, key order) are an explicit backend option — see S10. |
| `ir::serialise` | IR | CBOR-encoded tables plus optional provenance section. |

What the two generating backends emit *against* is specified separately, in
`CBOR_LIBRARY_CONTRACT.md`: the operations a CBOR library in any language must
offer for a generated codec to be correct and one-pass, grouped into profiles. The
IR is written to that interface rather than to one library, so a backend targeting
a different library — or a different language — reads the same tables.

Two things about the mapping are properties of the IR and belong here. A
`Dispatch::OnMajor` table selects over CBOR major types, which is why a
non-consuming major-type peek is the one lookahead primitive the contract makes
mandatory (profile P0). And where the target library puts major type 7 behind a
compile-time feature — as `tps_minicbor` does with `float` — `MajorSet` membership
for major type 7 must be feature-aware in the generated code: the IR records the
full set and the backend narrows it.

---

## 12. Questions for the IETF CBOR Working Group

This is the section the design most needs review on. Each item is a point where
RFC 8610 (or 9165/9682) is silent, under-determined, or determinate in a way
that implementations appear not to follow — and where a WG determination would
either change this design or let it be simplified. For each: what the standard
says, why a compiler cares, the options, the trade-offs, and what we propose as
a default pending a determination.

The common thread is that CDDL was specified as a *validation* language and is
increasingly used as a *compilation source*. Most of these gaps are invisible to
a validator and unavoidable for a code generator.

These items are the source for the *Open Design Questions* section of
[`draft-jod-cbor-codegen.md`](draft-jod-cbor-codegen.md), the WG input drafted
from this work. The numbering differs there because that document orders the
questions for a reader rather than by the order we found them: S1→Q1, S2→Q2,
S3→Q3, S4→Q5, S5→Q7, S6→Q4, S7→Q6, S8→Q9, S9→Q8, S10→Q10. S11 appears there as
Q1 sub-question (a), the remaining S1 sub-question below as Q1 sub-question (b),
and the first of the two questions folded into S10 as Q1 sub-question (c).

---

### S1. Is there a normative notion of a discriminable (deterministically matchable) schema?

**What the standard says.** Appendix C is explicit that type choice uses PEG
semantics, first match wins. So the *result* of matching is well-defined even
when several arms could match. What is not defined is any notion of a schema
whose arms are *disjoint*, i.e. one that can be matched without backtracking.

**Why a compiler cares.** A generated streaming decoder for a constrained target
cannot in general backtrack: backtracking requires either buffering the input or
a restartable decoder, both of which cost RAM that the target may not have. So a
code generator must either restrict itself to discriminable schemas, or impose a
buffering requirement on its users. Today each generator invents its own notion
of what it can handle — ours is `gen_common::type2_major_key` string equality —
and users have no portable way to know whether a schema will compile.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Status quo | No notion of discriminability; each tool defines its accepted subset | No interop. A schema that compiles with one generator may not with another, with no diagnostic vocabulary in common. Zero WG effort. |
| **(b)** Normative determinism profile | A companion document defines a *discriminator function* and a "CDDL-D" profile: a schema is in the profile iff all choice arms have pairwise-disjoint discriminators | Strong interop: tools agree on what compiles and why. Requires the WG to fix the discriminator precisely — major type only? major + tag number? major + first key? — and any such choice will exclude some schemas people have written. |
| **(c)** Informational guidance | A BCP-style document on writing discriminable schemas, with no normative profile | Cheap, useful to authors, no interop guarantee, no common diagnostics. |
| **(d)** Annotation | A registered control operator or directive by which an author *asserts* discriminability, which tools check | Explicit and opt-in; but adds language surface, and the check still needs (b)'s discriminator definition. |

**Trade-off at the heart of it.** A coarse discriminator (major type alone) is
cheap, universally implementable, and rejects useful schemas — notably any choice
between two differently-tagged items, or between two maps distinguished by a
discriminant key. A fine discriminator (major type, then tag number, then a
designated key) accepts far more real schemas, at the cost of a more complex
normative definition and a higher implementation floor.

**Measured, over 286 closed schemas from 54 RFCs and 11 drafts.** The trade-off
above is a claim about quantities, and it was written before any of them had
been measured. [`S1_DISCRIMINABILITY.md`](S1_DISCRIMINABILITY.md) reports the
measurement in full; `src/ir/discrim.rs` is the analysis, which is deliberately
*pure* — it computes the partition and discards it, so that nothing commits the
IR or its serialized form to a reading of S1 before the WG has taken one. The
headline, cumulative over the 174 schemas that contain a type choice:

| Discriminator strength | Band | Schemas fully discriminable |
|---|---|---|
| major type alone | head | 36% |
| + tag number | head | 37% |
| + literal value | head | **80%** |
| + container shape / key presence | header | 84% |
| + fixed array position | inner | 85% |
| + designated map key | inner | 86% |

Three results bear directly on the options above.

- **The coarse discriminator is not viable.** Major type alone leaves nearly
  two thirds of real schemas outside the profile.
- **The cost curve is not smooth, and the decisive rung is cheap.** Literal
  value takes the figure from 37% to 80%, more than every other rung combined,
  and in CBOR it is the same single read of a head as major type and tag number
  are. There is no buffering or lookahead implication anywhere in the head band.
- **The expensive end is worth very little.** The whole container band buys 6
  percentage points, and the *"two maps distinguished by a discriminant key"*
  case named above accounts for 2 choice sites out of 498. The obstacles that
  remain are, counted by distinct choice site rather than by arm pair,
  `open-payload` (25 sites) and `same-major` (19) ahead of `arrays` (17): an arm
  whose type is a subset of a sibling's, with nothing in the head to say which
  was meant. No rung of the ladder reaches those and no discriminator over the
  encoding can, because the arms are genuinely not disjoint. The one
  map-against-map overlap left in the corpus is a pair
  of COSE protected-header maps, where a trailing `* cose-label => cose-value`
  makes each map admit every key the other requires: the designated-key
  discriminator works only in a closed map, and COSE header maps are
  deliberately open. That case is **S11**, promoted out of S1 because every
  option here has to answer it.

**This revises our proposed default.** We would now propose the normative floor
at the head band — major type, then tag number, then literal value — with the
container band as an optional second level that an implementation may decline.
That is a materially cheaper implementation floor than the layered
discriminator proposed above, for 6 percentage points less reach, and it drops
the only rung whose cost depends on map entry order, which CBOR does not fix.
The diagnostic half of the proposal we would keep unchanged and press harder:
it is valuable at every discriminator strength, because `Dispatch::Ordered` is
RFC 8610's semantics and not a failure, and what an author needs to be told is
that they have left the subset.

**Our proposed default pending determination.** Implement (b)'s machinery with a
*layered* discriminator — major type, then tag, then literal value, then map
discriminant key — compute it in `Facts::first`, and emit a clear diagnostic
naming the two overlapping arms when determinization fails, while falling back to
`Dispatch::Ordered`. We would bring the layered discriminator definition and the
measured results over real schema corpora (COSE, CWT, EAT, TPS Client API) to the
WG as concrete input to (b).

#### Questions raised by the S1 measurement

The corpus surfaced four questions that S1 as drafted does not cover. Three have
now been placed. The extensible-map question is promoted to **S11** below,
because it is a determination in its own right rather than a detail of S1, and
because the corpus answers it against S1's fine reading. The array-order and
map-entry-order questions are folded into **S10**, because what both actually ask
about is the encoding rather than the matching semantics. The fourth stays here,
because it is a parameter of S1's own profile definition and not a separate
determination. Supporting numbers for all four are in
[`S1_DISCRIMINABILITY.md`](S1_DISCRIMINABILITY.md).

**Should `any .feature "..."` as a choice arm be discouraged, or blessed?** Every
`any` choice arm in the corpus — 4 sites, in RFC 9165 and RFC 9880 — is `any`
under a control operator, the feature-gated extension point. None is a bare
`any`. So the question is not whether `any` should be an arm, it is whether an
extension point may defeat dispatch. A profile could treat a feature-gated arm as
outside the choice while its feature is disabled, which costs nothing and is
probably what the authors intended; the alternative is to require that an
extension point be a socket, which at least has a declared shape. This one
belongs inside S1 because it changes what counts as an *arm* for the purpose of
the disjointness test, not what the test is.

---

### S2. Is map matching a search over orderings, and how exactly does cut constrain it?

**What the standard says.** RFC 8610 defines map matching twice, and the two
definitions are not equivalent.

Appendix C (Matching Rules), on the `type2` production — declarative:

> a map expression, which matches a valid CBOR map the key/value pairs of which
> **can be ordered in such a way that** the resulting sequence matches the group
> expression

That is an existential quantifier over orderings of the map's pairs; normatively
a *search*, with nothing said about how one is found.

§3.5.3 (Non-deterministic Order) — procedural:

> For each candidate name/value pair that the PEG algorithm would try, **a
> matching member is picked out of the entire map**. For certain group
> expressions, more than one member in the map may match.

That is a greedy pick with no reconsideration. §3.5.3 then prints its own
counter-example:

```cddl
do-not-do-this = {
  int => int,
  int => 6,
}
```

> When this expression is matched against "{3: 5, 4: 6}", the first group entry
> might pick off the "3: 5", leaving "4: 6" for matching the second one. **Or it
> might pick off the "4: 6", leaving nothing for the second entry.**

Under Appendix C that map **matches** — the ordering `3:5`, `4:6` exists. Under
§3.5.3 the outcome is indeterminate. The RFC resolves the disagreement by
exhortation rather than by ruling: *"the specification writer is simply urged to
not write pathologically non-deterministic specifications."*

Cut is then defined only in the vocabulary of the procedural reading. §3.5.4:

> once the member key matches the name part of an entry that carries a cut,
> other potential matches **for the key of the member** that occur in later
> entries in the group of the map are no longer allowed. In other words, when a
> group entry **would pick** a key/value pair based on just a matching key, it
> **"locks in" the pick** — this rule applies, independently of whether the
> value matches as well, so when it does not, **the entire map fails to match**.

"Would pick", "locks in" and "the entire map fails" all name steps in a process
that the declarative reading does not have. Appendix C's attempt to carry cut
across is a single clause whose operative word is left undefined:

> A key value matches its key type if the key value is a member of the key type,
> **unless a cut preceding it in the group applies**

Two further passages decide how far a cut reaches, and both are easy to miss
because both sit in the appendices. Appendix A (Parsing Expression Grammars), on
prioritized choice:

> The two alternatives listed are to be tested in left-to-right order, locking
> in the first successful match and disregarding any further potential matches
> within the choice (**but not disabling alternatives in choices containing this
> choice, as a cut (Section 3.5.4) would**).

The parenthetical is a positive statement about cut: a PEG prioritized choice
does not disable alternatives in *containing* choices, and a cut does. And
Appendix C again, on the `occur` production, citing §3.2:

> An occurrence indicator modifies the group given to its right by requiring the
> group to match the sequence to be matched exactly for a certain number of
> times (see Section 3.2) in sequence, i.e., **it acts as a (possibly infinite)
> group choice** that contains choices with the group repeated each of the
> occurrences times.

So an occurrence indicator *is* a containing group choice — the thing Appendix A
says a cut disables.

**Why a compiler cares.** Four reasons, in increasing order of severity.

1. **Our implementation is incomplete against this.**
   `cbor_check::try_match_map_choice` is greedy with a `consumed` bitmap and
   never reconsiders an assignment. For a schema like
   `{ ? a: int, ? b: int/tstr, * tstr => any }` and a map where the greedy choice
   of which entry claims which key matters, greedy can report a mismatch where an
   ordering exists. We should fix this, but *what* to fix it to is the question.
   The cut half of that gap was `CBOR_CHECK_DEFECTS.md` D4 and is now fixed —
   `cbor_check` reads the cut and locks the pair in, so both matchers agree
   there. What is left is the greedy assignment itself, which is the S2 policy
   and not a defect because Appendix C fixes no ordering, plus the
   occurrence-over-a-group-choice half, D6, on which `ir::interp` is still the
   only one of the two that is right.
2. **The complexity is not obvious, and the obvious reading is pessimistic.**
   "Exists an ordering" reads as factorial. It is not: assigning map keys to
   group entries subject to per-entry occurrence bounds is a **degree-constrained
   bipartite matching** (b-matching) problem, solvable in polynomial time by
   max-flow. This matters a great deal — it means the normative semantics is
   *tractable*, and the widespread greedy implementations are an unforced
   incompleteness rather than a necessary compromise. We think this observation
   is worth putting in front of the WG regardless of what else is decided.
   The polynomial argument holds when entry value-types can be tested
   independently of the assignment; nested groups with their own choices can
   reintroduce search, which is exactly the boundary the WG could draw.
3. **Cut has no declarative definition, and the candidates are not
   equivalent.** Supplying one means choosing how "a cut applies" restricts the
   set of legal assignments. There are at least three inequivalent answers.

   **(A) Static, key-type exclusion.** For each cut-carrying entry `E`, delete
   from the assignment relation every edge from a member whose key is in
   `keytype(E)` to any entry textually after `E`. Computable without knowing the
   assignment, hence compatible with the existential reading, and it reproduces
   §3.5.4's motivating example: in `{ ? "optional-key" ^ => int, * tstr => any }`
   the edge from `"optional-key": "nonsense"` to the wildcard is deleted, so the
   pair can only go to the first entry, which requires `int`, and the map fails.

   **(B) Dynamic, picked-member exclusion.** The cut excludes only the member
   `E` actually claimed. This is the more literal reading of the prose — *"other
   potential matches for **the** key of **the member**"*, definite and singular,
   naming the pair just picked. But under a free existential it makes cut a
   **no-op on any optional entry**: the search simply declines to let the first
   entry pick at all (`?` permits zero), the wildcard takes the pair, and the
   map matches — the outcome §3.5.4 exists to prevent. So reading (B)
   presupposes §3.5.3's procedural semantics and is incompatible with
   Appendix C's.

   **(C) Mandatory claim.** A member whose key is in `keytype(E)` *must* be
   assigned to `E` or to an entry at or before it, and the map fails if it
   cannot be. Agrees with (A) on the cases above, differs in general, and states
   the rule as an obligation rather than as an edge deletion.

   **Why this has gone unnoticed.** (A) and (B) are indistinguishable for every
   `:`-keyed entry. The grammar is `memberkey = type1 S ["^" S] "=>" / bareword
   S ":" / value S ":"`, so a `:` key is always a bareword or a literal value and
   therefore a **singleton type** — and with a singleton key type, "the member
   whose key matched" and "every member whose key is in the key type" are the
   same member. Since §3.5.4 makes `:` imply a cut, essentially all deployed
   CDDL sits where the readings coincide. They diverge only for an explicit `^`
   on a `type1 =>` memberkey with a non-singleton key type, such as
   `? tstr ^ => int`, which under (A) matches no map of two or more text keys and
   under (B) matches many. That construct appears nowhere in the 662-block IETF
   corpus, so this half of the question is latent — but a generator still has to
   choose, and two generators choosing differently emit decoders that disagree
   on the same wire bytes.
4. **The scope rule the text does give breaks a Standards Track schema**, which
   is the subsection below.

**A published counter-example: RFC 9880 Appendix A.**

RFC 9880 (*Semantic Definition Format (SDF) for Data and Interactions of
Things*, Standards Track, January 2026) states SDF's normative syntax as CDDL in
Appendix A, "Formal Syntax of SDF". It contains:

```cddl
jso-items = {
     ...
     ? ((type: "number" / "string" / "boolean" / "integer")
        // compound-type
        // $$SDF-EXTENSION-ITEMTYPE
        // (type: text .feature "itemtype-ext")     ; EXTENSION-POINT
       )
     ...
   }

compound-type = (
  "type" => "object"
  ? required: [+text]
  ? properties: named<dataqualities>
)
```

Match a map containing `"type": "object"`. Arm 1's memberkey is the bareword
`type`, so it carries an implied cut. The key matches, the cut locks in, and the
value `"object"` is not in `"number" / "string" / "boolean" / "integer"`. Per
§3.5.4 the entire map fails; per Appendix A's parenthetical the cut disables the
alternatives of the containing choice, so arms 2, 3 and 4 are never tried.
`compound-type` is unreachable, and so is the arm the document itself labels
`; EXTENSION-POINT`. The construct is wrapped in `?`, which Appendix C makes a
further containing choice, so the zero-repetition escape is disabled too.

The detail that makes this more than pedantry is `compound-type`'s first entry.
It writes `"type" => "object"` with an explicit `=>` and a literal key,
declining the `:` shortcut and so declining the cut. The author knew about cut
and was managing it by hand — and the precaution is useless, because the cut
that kills `compound-type` sits in arm 1, not in `compound-type`. An author
following the specification carefully cannot avoid this. RFC 9880 is co-edited
by one of RFC 8610's authors, which is reason enough to conclude that the
literal reading is not the intended one.

**The collision.** Two requirements, each pinned by a published document, cannot
both be satisfied:

* §3.5.4's own `extensible-map-example` requires a cut to **survive** the
  zero-repetition alternative of its own `?`. Otherwise the search declines to
  pick and the wildcard absorbs the pair.
* RFC 9880's `jso-items` requires a cut to **stop at** a `//` boundary.
  Otherwise three of its four arms are dead.
* Appendix C says those are the same construct.

So "a cut is scoped to the group-choice alternative it was written in" gives the
wrong answer for §3.5.4's example, and "a cut escapes containing choices" gives
the wrong answer for RFC 9880. **The rule cannot be stated over the desugared
grammar at all.** It is expressible only over surface syntax, distinguishing a
`//` the author wrote from a group choice introduced by expanding an occurrence
indicator — a distinction Appendix C explicitly denies. Settling S2 therefore
means amending Appendix C's `occur` paragraph or Appendix A's parenthetical, not
only clarifying §3.5.4.

**What a determination has to settle.** Three things, minimally: (i) which of
Appendix C and §3.5.3 governs map matching; (ii) whether a cut's exclusion ranges
over the key *type* or the picked *member*; (iii) whether a cut's reach stops at
a group-choice alternative, and if so whether occurrence-induced choices count.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Greedy-with-cut normative | Define map matching as a single left-to-right greedy pass, cut as a commit point | Cheap, bounded memory, matches what several implementations already do. Changes the language: rejects data the current normative text accepts. Would need to be an explicit (and breaking) update. |
| **(b)** Confirm search semantics, specify the algorithm class | Keep "exists an ordering", and state normatively that it is a b-matching problem with a given reduction, plus precise cut propagation rules | Faithful to current text; makes conformant implementation achievable rather than folkloric; polynomial. Higher implementation floor for simple validators; the cut rules need careful drafting. |
| **(c)** Determinism constraint | Declare schemas where greedy and search differ to be ill-formed, and require tools to diagnose | Keeps implementations cheap *and* keeps the text; but "greedy and search differ" is itself a non-trivial static analysis, and it is a third notion of determinism alongside S1 and S3. |
| **(d)** Profile split | Core CDDL = greedy; a "full matching" profile = search | Lets constrained validators be simple and complete w.r.t. their profile. Two semantics for one syntax is a documentation and interop hazard. |

**Our proposed default pending determination.** Implement (b): b-matching for map
groups, with cut handled by materializing an effective cut flag per entry during
L7 and treating a cut-matched key as removed from the candidate set. Emit a
diagnostic when greedy and search would differ, which both serves option (c) if
the WG goes that way and gives us the evidence of how often it happens in
practice.

**The cut-scoping reading we implemented, and why.** Phase 2 forced the second
half of this question — "does a cut in choice 1 of a group affect matching in
choice 2" — to be answered, because nothing matches until it is. `ir::interp`
gives every automaton edge a **scope**: the chain of enclosing group-choice
alternatives, outermost first, each identified by its `ChoiceId`. A fired cut
claims a key/value pair only against edges in the same *universe*, where a
universe is defined by one chain being a prefix of the other.

That rule is pinned at both ends by cases that cannot both be satisfied by
anything cruder. `{(a: int) // (a: tstr)}` against `{"a": 1}` must match: the
first alternative's `a: int` carries an implicit cut (§3.5.4), and `tstr` fails
it, so a cut that escaped its alternative would reject a map the RFC plainly
accepts. Meanwhile §3.5.4's own `extensible-map-example = { ? "optional-key" ^
=> int, * tstr => any }` must *reject* `{"optional-key": "non-int-value"}`, so a
cut must still reach a sibling entry within the same alternative — and, because
the scope is a chain rather than a flag, a cut written inside parentheses still
binds at the splice site. The prefix test is the weakest rule that does both.

Two consequences are worth taking to the WG with the question. The scope has to
be keyed on the *choice*, not on the unrolled repetition, or an occurrence's
expansions stop sharing a universe and a cut inside `* (a: int)` becomes
per-repetition. And the same discipline is needed independently in a sequential
engine: a failed alternative there must not leave its cut set for its siblings,
which is a bug we shipped briefly and caught only because the policy lattice's
monotonicity is asserted rather than assumed.

Note what that amounts to: the prefix test is the surface-syntax rule the
collision above says is the only workable one. `//` is a cut barrier and an
occurrence indicator is not, even though Appendix C says both are group choices.
We implement reading (B) — `{ ? tstr ^ => int, * tstr => any }` accepts
`{"a": 1, "b": "x"}`, because the first entry's edge is no longer live once it
has claimed `"a"` — and we accept RFC 9880's `jso-items`.

**What our reading costs, measured.** The surface-syntax rule is not free. With
a cut on a non-singleton key type the verdict becomes sensitive to encoding
order:

```cddl
m = { ? tstr ^ => int, * tstr => any }
```

| Input | `Search`/`Backtrack` | `Search`/`Committed` | `Greedy`/either |
|---|---|---|---|
| `{"a": 1, "b": "x"}` | match | match | match |
| `{"b": "x", "a": 1}` | match | **no match** | **no match** |

The same two pairs in the other encoding order give a different answer under
every policy that commits on occurrence. Map matching is supposed to be
order-independent by construction — that is exactly what Appendix C's "can be
ordered in such a way" buys — and a cut on a non-singleton key type takes it
away from every reading a one-pass decoder can implement. Full backtracking
recovers order-independence and cannot be implemented in one pass. We know of no
reading of the current text that gives both, which is the sharpest argument we
have that S2 needs a determination rather than a convention.

Every verdict claimed in this subsection — the table above, the RFC 9880
`jso-items` case, cut not crossing a `//` arm even through a named-group splice,
cut being transparent to an occurrence, and reading (B) over reading (A) — is
pinned by `the_s2_cut_readings_this_crate_implements_are_pinned` in
`tests/ir_differential.rs`. If a determination changes any of them, that test is
where the change surfaces.

---

### S3. In what order are occurrence expansions tried, and is heterogeneous repetition a regular-language membership test?

**What the standard says.** Appendix C: an occurrence indicator "acts as a
(possibly infinite) group choice that contains choices with the group repeated
each of the occurrences times". Group choices use PEG semantics, first match
wins. **The order of the expansion's choices is not stated.**

**Why a compiler cares.** With PEG semantics, order is the whole answer.
Consider `[* int, * int]` against `[1, 2, 3]`. If the expansion of `*` is ordered
by increasing repetition count, the first star matches zero times and the second
takes all three. If ordered by decreasing count — the greedy reading, and the one
most implementations use — the first star takes all three. Both are consistent
with "a group choice containing the group repeated each of the occurrence times";
the text does not pick one. For a schema where the two stars have different value
types the choice is observable, and for a generated parser it determines the
entire control-flow shape.

Separately: if occurrence is a group choice and group entries may reference other
groups, then an array group's language is in general **context-free**, not
regular. `a = (1, a)` with `[a]` is syntactically legal and the text does not
forbid it. Our implementation clamps at `MAX_DEPTH = 8`, which is an arbitrary
non-conformance.

**Measured, on a specification in the field.** `[* a, * b]` is easy to dismiss as
a schema nobody writes, so the corpus carries RFC 9052 §4.4's `Sig_structure`
verbatim. Its optional `sign_protected` sits in the middle of the array and its
type overlaps `external_aad`'s — `h''` satisfies both — so the four-element
`COSE_Sign1` body matches only if the optional element can be given back after
the elements following it fail. Greedy-and-committed rejects it; the backtracking
reading accepts it; both verdicts are exact. A one-pass verifier generated from
that fragment accepts every multi-signer `COSE_Sign` and rejects every
`COSE_Sign1`, data-dependently, on the signature-verification path. §14 Phase 2
has the measurement.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Specify greedy (longest-first) | State that occurrence expansion is ordered by decreasing repetition count | Matches most implementations and most author intent. Makes `[* a, * b]` with overlapping `a`,`b` behave surprisingly (second star starves), but *predictably*. Simple to implement. |
| **(b)** Specify lazy (shortest-first) | Ordered by increasing count | Arguably the more natural reading of "repeated each of the occurrences times" as an enumeration. Contradicts existing implementations. |
| **(c)** Declare sequence matching to be a regular-language membership test | Drop PEG ordering for occurrence; define array-group matching as "the element sequence is in the language of the group", with groups restricted to be non-recursive (or recursion handled as a context-free membership test) | Cleanest semantics; licenses NFA→DFA compilation, which is the efficient implementation; makes `[* a, * b]` match whenever *any* split works. Requires the WG to decide the recursion question, and changes the normative model from PEG to language membership for this construct. |
| **(d)** Forbid ambiguity | Require that occurrence expansions be unambiguous, diagnose otherwise | Sidesteps the order question entirely; a fourth determinism notion; some real schemas become ill-formed. |

**Related sub-question for the WG: is group recursion legal?** Is `a = (1, a)`
well-formed, and if so is `[a]` a context-free language? Options: forbid group
recursion explicitly (every implementation effectively does, by clamping or
stack overflow); allow it and require a CFG membership test; or allow it only
where it is tail-position (equivalent to a regular language). Our strong
preference is to forbid it explicitly — it costs authors nothing and removes an
unbounded-memory hazard from every implementation.

**Our proposed default pending determination.** Implement (c) for non-recursive
groups — compile occurrence patterns to an NFA, determinize where possible, and
fall back to NFA simulation — because it accepts the most schemas and is the
efficient implementation. Forbid group recursion with a diagnostic, replacing
`MAX_DEPTH`. Where greedy and language-membership differ, emit a warning, giving
us data for (a) vs (c).

---

### S4. Should the Control Operators registry carry machine-readable compiler metadata?

**What the standard says.** RFC 8610 §3.8 notes that "control operators are an
extension point for CDDL; additional documents may want to define additional
control operators", and §6.1 establishes the IANA CDDL Control Operators
Registry. The registry records the operator name and a reference. Nothing more.

**Why a compiler cares.** A tool meeting an unregistered or unimplemented
operator currently has exactly one safe behaviour: warn and ignore, which is
what `validator` does. But "ignore" is not safe for a *code generator* —
ignoring `.size` produces a decoder that accepts out-of-range data, which is a
silent correctness failure rather than a diagnostic. To do better, a tool needs
to know, for an operator it does not implement, at least: does it constrain the
value or the representation? Is it statically foldable? Does it affect the
discriminator (S1)? Is it decidable at all?

That information exists in each operator's defining document, in prose. It is
not available to a tool.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Status quo | Registry stays name + reference | Zero effort. Every tool hand-codes a table of known operators and cannot behave safely on unknown ones. |
| **(b)** Add a structured "compiler profile" column | Each registration states: value-vs-representation, foldable yes/no, affects-discriminator yes/no, decidable yes/no | Low cost, immediately useful, gives tools a principled default for unknown-but-registered operators. Requires agreeing the vocabulary, and retrofitting existing registrations. |
| **(c)** Define operator *classes* and require new registrations to declare one | A small closed set: value-predicate, representation-predicate, string-grammar, computed-literal, feature-gate, intersection | Cheapest to specify and easiest to implement generically — a tool handles a whole class. Classes may not partition cleanly, and the set may need extension later (which is itself a registry). |
| **(d)** Require a formal semantics per operator | e.g. a reduction to a core calculus | Most rigorous; far more WG effort than the problem warrants; likely to stall. |

**Our assessment.** This is probably the **highest leverage, lowest cost** item
on this list, and the one where our implementation gives the most useful
evidence. Our IR needs exactly this classification to handle `Node::Opaque`
sensibly — note the `class: CtlClass` field in §7.2 — and we will have a
concrete, implementation-tested vocabulary to propose. We would advocate (c)
with (b) as the recording mechanism.

---

### S5. How should non-literal tag numbers interact with discrimination?

**What the standard says.** RFC 9682 §3.2 extends tags to
`head-number = uint / ("<" type ">")`, motivated by RFC 9277's tag range
1668546817–1668612095. So a tagged type's tag number may be an arbitrary type
expression.

**Why a compiler cares.** Tag number is one of the most useful discriminators
available (S1): a choice among differently-tagged items is extremely common and
compiles to a clean jump table. A tag number given as a *type* may be a range, a
union of ranges, or something not statically enumerable at all — in which case
the jump table degrades to a sequence of range tests, or to no discrimination
whatsoever. `TagSel` in §7.2 exists precisely to carry this distinction.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Status quo | Any type permitted as head-number | Maximum expressiveness; discrimination quality varies unpredictably with how the author wrote the tag type. |
| **(b)** Require statically enumerable head-numbers | Restrict to literals, ranges, and unions thereof | Guarantees tag discrimination always works; excludes head-numbers computed via control operators or referencing non-trivial types. Probably covers every real use. |
| **(c)** Guidance only | Note in a BCP that non-enumerable head-numbers defeat tag-based dispatch | Cheap, no restriction, authors can still write undiscriminable schemas unknowingly. |

**Our proposed default.** Support (a) in the IR via `TagSel::Dynamic`, implement
static enumeration for literals/ranges/unions, and diagnose when a head-number
defeats dispatch. We would report to the WG whether `TagSel::Dynamic` ever
actually occurs in practice, as input to whether (b) costs anyone anything.

---

### S6. Is there a normative algorithm for type-vs-group kind inference?

**What the standard says.** Appendix C is candid about the difficulty:

> Note that whether the name defined by a rule stands for a type or a group
> isn't always determined by syntax alone: e.g., "a = b" can make "a" a type if
> "b" is a type, or a group if "b" is a group. More subtly, in "a = (b)", "a" may
> be used as a type if "b" is a type, or as a group both when "b" is a group and
> when "b" is a type … this semantic processing may need to span several levels
> of rule definitions before a determination can be made.

It describes the problem precisely and specifies no algorithm.

**Why a compiler cares.** Kind determines everything downstream: whether a bare
`Foo,` inside a map is a group inclusion to be spliced or a type to be matched;
whether `~Foo` is legal; whether a rule can be the target of `//=`. Our
implementation currently resolves this by trying `ast::group_arms` and treating
`Some` as "group" (see `ast::resolve_group`'s `GrpEntBody::Type` arm, which
re-derives the kind at match time from a bare typename). That is a heuristic
standing in for an analysis.

**A published RFC already depends on the answer.** RFC 9528 (EDHOC) Appendix C.2
writes

```cddl
EAD_1 = 1* ead
```

which is a group rule by Appendix B's second alternative — `assigng` admits
plain `=`, and `grpent` begins with an optional `occur`. We reject it: having
read `EAD_1 =` our PEG enters the `type` production, parses `1` as a uint
literal, and has nowhere to put the `*`. So the kind question is not confined to
the subtle cases Appendix C discusses; it decides whether a tool can read a
standards-track protocol's extension schema at all. This case needs only one
token of lookahead past the literal — a `*` there can only be an `occur`,
because neither `rangeop` nor `ctlop` can begin with `*` — which is useful to
the discussion of how much lookahead CDDL should require of a conforming
parser. `CORPUS_FINDINGS.md` F1 has the minimisation.

Note also that the RFC's own example `a = (b)` is genuinely *ambiguous*, not
merely hard: `a` may be used as a type or a group, and which it is depends on the
use site, not the definition. So kind may need to be a property of a
(rule, use-site) pair, or rules may need to be kind-polymorphic.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Status quo | Each implementation infers as it sees fit | Implementations disagree on edge cases; schemas are non-portable in exactly the cases the RFC flags as subtle. |
| **(b)** Specify a fixpoint algorithm | Normative least-fixpoint over the reference graph, with a stated rule for the ambiguous `a = (b)` case (e.g. kind-polymorphic, resolved per use site) | Portability for the subtle cases. Moderate drafting effort. Matches what a compiler must do anyway. |
| **(c)** Optional kind annotations | Syntax by which an author declares intent, e.g. the existing `(b,)` convention made normative | The RFC already *recommends* `(b,)` as a human convention; promoting it to significant syntax is a small, backward-compatible change that eliminates the hard cases. Changes the language, and existing schemas without the comma stay ambiguous. |
| **(d)** Forbid the ambiguous forms | Require that a rule's kind be syntactically determined | Simplest for tools; breaks existing schemas; loses genuinely useful kind-polymorphic rules. |

**Our proposed default.** Implement (b) as pass L3 — a least fixpoint over the
reference graph producing `Kind::{Type, Group, Either}` — and treat `Either` as
resolved per use site, diagnosing a use site where neither works. We would
offer the algorithm to the WG as candidate normative text, since we have to write
it regardless.

---

### S7. What is the minimum a conforming tool must do with computed literals and embedded grammars?

**What the standard says.** RFC 9165 §2 is unusually explicit about tool limits:

> For these operators, as with all control operators, targets and controllers are
> types. The resulting type is therefore formally a function of the elements of
> the cross-product of the two types. **Not all tools may be able to work with
> non-unique targets or controllers.**

So `.plus`/`.cat`/`.det` over non-singleton types yield a set of literals, and
the RFC anticipates tools declining. Separately, §3 defines `.abnf`/`.abnfb`,
which embed an entire ABNF grammar inside a CDDL type, and RFC 8610 §3.8.3
defines `.regexp` with XSD regular expression semantics.

**Why a compiler cares.** `.plus`/`.cat`/`.det` over singletons are a
constant-folding delight — pure compile-time arithmetic, exactly pass O1, and
currently not folded at all in our implementation. Over non-singletons they
produce a literal *set*, which is still perfectly good for discrimination (it
becomes `FirstSet::Texts { exact, open: false }`), but the cross-product can be
large. `.abnf` and `.regexp` are a different category entirely: they require
embedding an ABNF engine and an XSD-conformant regex engine respectively, and the
latter is why `gen_common::emit_regexp_todo` exists — we emit a comment saying
the constraint is not enforced, which is honest but not conformant.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Status quo | "Not all tools may be able to" stands as the only guidance | A tool may silently not enforce a constraint. For a validator that is a soundness hole; for a code generator it ships a decoder that accepts invalid data. |
| **(b)** Require explicit refusal | A conforming tool that cannot evaluate a control operator MUST reject the schema rather than ignore the operator | Closes the silent-unsoundness hole at zero specification cost. Makes some tools reject schemas they currently process usefully — including ours, today. |
| **(c)** Define conformance levels | e.g. "CDDL-core" (no embedded grammars), "CDDL-full" | Lets constrained tools be honestly conformant at a stated level. Another profile to document and track. |
| **(d)** Bound the cross-product | Specify a minimum cross-product size tools must support, or require singleton operands | Makes `.plus`/`.cat`/`.det` portably implementable. Restricts a feature whose generality may have real users. |

**Our proposed default.** (b) in spirit: fold singleton and small-cross-product
computed literals in O1; represent larger ones as literal sets; and for
`.abnf`/`.abnfb`/`.regexp`, **reject at codegen with a clear error** rather than
emit an unenforced-constraint comment, while the interpreter keeps the current
warn-and-skip behaviour behind an explicit flag. This is a behaviour change from
today's `emit_regexp_todo` and is deliberate.

---

### S8. Must generic instantiation terminate?

**What the standard says.** RFC 8610 §3.10 and Appendix C: "Rule names can have
generic parameters, which cause temporary assignments within the right-hand sides
to the parameter names from the arguments given when citing the rule name."
Nothing about termination.

**Why a compiler cares.** A rule like `a<t> = [t, a<[t]>]` is polymorphic
recursion: each instantiation requires a new, strictly larger instantiation, so
monomorphization does not terminate. Every implementation we are aware of
monomorphizes. A monomorphizing tool meets this as an out-of-memory condition or
an arbitrary depth cap, not a diagnostic.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Forbid polymorphic recursion | Require that the set of instantiations reachable from the root be finite; tools MUST diagnose | Enables monomorphization, which is what everyone does; costs authors nothing identifiable; turns an OOM into an error message. |
| **(b)** Permit it, require non-monomorphizing implementation | Instantiation handled by type-passing or boxing at runtime | Preserves full generality. Substantially raises the implementation floor, for no known use case, and is hostile to `no_std` codegen. |
| **(c)** Silence | Status quo | Implementation-defined failure mode on a legal schema. |

**Our assessment.** This looks like an easy, uncontroversial WG win: (a) codifies
universal practice and converts a crash into a diagnostic. We implement (a) in
L4, memoizing on `(RuleId, [NodeId])` and erroring when the instantiation
worklist exceeds a bound *with a message naming the growing instantiation chain*,
which is the actionable form of the diagnostic.

---

### S9. Are `.within` and `.and` subtype assertions that tools may check statically?

**What the standard says.** RFC 8610 §3.8.5 defines `.within` and `.and`. Both
have data-level "must match both" semantics. `.within` additionally expresses
author *intent* that the target type is a subtype of the controller type — that
is the point of having it as distinct from `.and`.

**Why a compiler cares.** Two things. First, if the subtype relation is
checkable, `.within` is a valuable static assertion and a tool should report
violations — an author who writes `tstr .within int` has made an error that
data-level semantics will only reveal as "nothing ever matches". Second, for
codegen, an intersection that is provably empty should be a hard error, and an
intersection that narrows a type (e.g. `int .within 0..10`) should narrow the
generated Rust type and the discriminator. Both require a lattice meet operation
on types, which is `Node::Within` / `Node::And` plus `FirstSet` intersection in
this design.

The difficulty: general subtyping over CDDL with recursion and arbitrary control
operators is not decidable. A decidable fragment has to be identified.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Data-level only | Both operators mean "matches both", nothing static | What implementations do now. `.within` and `.and` become semantically identical, which makes `.within`'s existence pointless. |
| **(b)** Require a static check over a defined decidable fragment | Specify the fragment (e.g. non-recursive, control operators restricted to value predicates) and require tools to check within it | Makes `.within` do what it is for. Needs the WG to define the fragment — real drafting work. |
| **(c)** Permit static checking, specify nothing | State that a tool MAY reject a `.within` it can prove violated | Cheap. Portability hazard: a schema accepted by one tool is rejected by another, both conformant. |
| **(d)** Deprecate `.within` | If it is not statically checked, it adds nothing over `.and` | Honest simplification; loses documentation value; breaks existing schemas. |

**Our proposed default.** (c) in practice: implement a `FirstSet` meet, report
provably-empty intersections as errors and provable `.within` violations as
warnings, and keep data-level semantics as the fallback for anything outside the
fragment we can decide. We would bring the fragment we end up implementing to the
WG as a candidate for (b).

---

### S10. Should a schema be able to state the CBOR encoding profile it expects?

**What the standard says.** Nothing — by design. CDDL describes the data model;
RFC 8949 §4.2 describes deterministic encoding; the relationship between a schema
and an encoding profile is left to the protocol specification's prose.

**Why a compiler cares.** A *generated encoder* must choose: definite or
indefinite length for arrays/maps/strings, minimal or non-minimal integer width,
map key ordering. A *generated decoder* for a constrained target benefits
enormously from being allowed to assume definite-length containers — it can read
the count from the head and avoid the streaming state machine and the
unbounded-nesting handling that indefinite length requires. Today that assumption
cannot be expressed in the schema, so it has to be a code generator flag, which
means the schema is not a complete specification of the interface.

Note a naming hazard for any WG discussion: RFC 9165's `.det` is "string
concatenation with dedenting", nothing to do with deterministic encoding. Any
proposal in this area needs a different name.

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Out of scope | Encoding profile stays in the protocol spec's prose | Preserves CDDL's clean separation between data model and encoding. Leaves generated codecs under-specified by the schema; every generator invents a flag. |
| **(b)** A registered control operator | e.g. `.det8949` or similar on a type | Expressible per-type, uses the existing extension point. Mixes encoding concerns into type syntax, which is the separation (a) is protecting. |
| **(c)** A module- or file-level directive | With CDDL modules arriving (`draft-ietf-cbor-cddl-modules`), a directive is a natural home | Keeps encoding out of type syntax while making it part of the schema artifact. Depends on the modules work landing, and on directives being the right granularity. |
| **(d)** A separate companion artifact | A profile document or annotation file alongside the CDDL | Zero language change. Another file to keep in sync; tooling must agree on its format, which is a new specification anyway. |

**Our proposed default.** (a) for now — a backend option on `gen_encoder` and
`gen_decoder`, recorded in the IR header's profile flags so a serialized IR is
self-describing. We raise it with the WG as (c), because the modules work is the
natural vehicle and because "may I assume definite-length" is the single
highest-value assumption for constrained-target codegen.

**Two questions folded in from the S1 measurement.** Both were first recorded
under S1 and both belong here instead, because what they ask about is the
encoding rather than the matching semantics.

*Is `[* a] / [* b]` intended to be order-dependent?* Both arms accept the empty
array, so under PEG semantics the first wins for empty input. The order is
invisible to a *validator* — both arms accept `[]`, so the verdict is the same
either way — and bites only a code generator, which must pick one arm's decoder
to run. The corpus evidence is one authoring decision: `allowed-types` from
RFC 9165 §4, which RFC 9880 reuses almost verbatim, accounting for 12 of the 105
`arrays` pairs and counted twice per document because blocks and concatenations
are measured separately. Being a generator-conformance question, its natural
answer is the same vehicle as (c) above: let the schema artifact say which arm a
generator should emit a decoder for, rather than leaving it a consequence of PEG
order that no validator can observe and no author can see.

*Does a determinism profile need to say anything about map entry order?* Map key
ordering is already one of the choices listed above that a schema-stated encoding
profile would fix, and S2 is map matching as a search over orderings. The
S1-specific part is narrow: the `key` rung is the only rung of S1's ladder whose
cost depends on encoding order, and S1's revised default sidesteps it by dropping
the rung. So the only thing left here is to confirm that a stated profile *may*
fix key order — which would make the `key` rung affordable for schemas that opt
in, and is therefore a reason to keep that rung as an optional second level
rather than deleting it outright.

---

### S11. Must a determinism profile exclude extensible maps, or can it dispatch on them?

Promoted from a sub-question of S1 after the corpus measurement, because every
option for S1 has to answer it and the answer is the same whichever floor S1
picks.

**What the standard says.** Nothing directly, because this is a question about
S1's profile and S1 does not exist yet. The two relevant facts are that RFC 8610
gives an open map entry `* keytype => valuetype` no special status, and that
Appendix C's map matching is order-independent — so a trailing wildcard entry
makes a map admit every key any sibling arm requires.

**Why a compiler cares.** The designated-map-key rung of S1's ladder — dispatch a
choice between two map-shaped arms by finding a key that only one of them
admits — works only in a *closed* map. One open entry defeats it completely, and
no refinement of the analysis can repair that, because with the wildcard present
the arms genuinely are not disjoint. The corpus instance is CoRIM's protected
header maps:

```cddl
protected-corim-header-map = protected-corim-header-map-inline /
                             protected-corim-header-map-hash-envelope

protected-corim-header-map-inline = {
  &(alg: 1) => int
  &(content-type: 3) => "application/rim+cbor"
  meta-group
  * cose-label => cose-value
}

protected-corim-header-map-hash-envelope = {
  &(alg: 1) => int,
  &(payload_hash_alg: 258) => int
  &(payload_preimage_content_type: 259) => "application/rim+cbor"
  ? &(payload_location: 260) => tstr
  meta-group
  * cose-label => cose-value
}
```

Key *presence* looks like a discriminator until the trailing
`* cose-label => cose-value` is read. With it, a header map carrying the union of
both key sets matches both arms. COSE header maps are extensible by design, so
this is the principal map idiom in the groups this work targets rather than a
corner case — which is what makes it a determination rather than a footnote.

It is also the whole of the measured `maps` obstacle: 1 overlapping pair at 1
choice site in 1 document, and the reason the designated-key rung buys only 2
choice sites out of 498. So the question is not "how do we dispatch the remaining
map cases" but "is map dispatch worth defining at all, given that the idiom it
was wanted for is the one it cannot handle".

**Options.**

| Option | Description | Trade-offs |
|---|---|---|
| **(a)** Require closed maps in a choice | A map-shaped choice arm may not carry an open entry | Simple, and dispatch is then always sound. Excludes COSE header maps, which is to say it excludes the main reason anyone wanted map dispatch. |
| **(b)** Author-nominated discriminant key | The author declares which key discriminates; tools check that each arm's declared value is unique and that no arm's open entry can supply another arm's | Keeps extensible maps in the profile, and makes the dispatch *declared* rather than inferred, which is also the better diagnostic. Needs new syntax or a control operator, and the check is non-trivial. |
| **(c)** Arm order as the tie-break for extensible maps | Closed arms dispatch; extensible arms are tried in order | Keeps everything in the profile with no new syntax. Two-tier definition: a profile that is sometimes a disjointness property and sometimes a priority rule is harder to explain and harder to diagnose against. |
| **(d)** Out of profile, with a diagnostic | Extensible-map choices are simply not discriminable; tools report it, naming the open entry, and fall back to ordered trial | Honest, and costs nothing to specify. Leaves the principal map idiom needing a buffer, which is the outcome a constrained implementer most wants to avoid. |

**Our proposed default pending determination.** (d) in the implementation,
because it is what the pure analysis already does and because it commits nothing;
(b) as what we would argue for at the WG, because it is the only option that
keeps COSE-shaped schemas dispatchable, and because a nominated key is
information the author has and the analysis cannot recover.

One caveat on (b), from the corpus case itself, because it is easy to overstate
what an annotation buys. CoRIM's two arms *do* each require a key the other does
not — key 3 for the inline arm, keys 258 and 259 for the hash-envelope arm — so a
nominated key exists. But each arm's `* cose-label => cose-value` admits the
other's key, so (b) would also oblige the author to narrow the open entries to
exclude the nominated keys. That is a schema change and not a pure annotation,
which is worth saying plainly. It is a small and local change, and it is the same
discipline S1's authoring guidance asks for in general: keep the key types of
entries that could claim the same member disjoint.

---

### Summary of WG items

| ID | Topic | Our view of priority | Cost to WG | Blocks implementation? |
|---|---|---|---|---|
| S4 | Control-operator registry metadata | **Highest leverage** | Low | No — we proceed with our own classification |
| S8 | Generic instantiation termination | Easy win | Low | No — we forbid and diagnose |
| S2 | Map matching: search vs greedy, cut propagation | **Most consequential** | Moderate–high | No, but our choice may diverge from the eventual determination |
| S3 | Occurrence expansion order; group recursion | **Most consequential** | Moderate–high | Same |
| S1 | Discriminability profile | High value for interop | High | No — we define our own and fall back to ordered |
| S11 | Extensible maps in a determinism profile | Decides whether map dispatch is worth defining | Low–moderate | No — out of profile, diagnosed |
| S6 | Kind inference algorithm | Portability of subtle cases | Moderate | No — we implement a fixpoint |
| S7 | Minimum control-operator conformance | Soundness | Low–moderate | No — we reject rather than ignore at codegen |
| S9 | `.within` / `.and` static checking | Makes `.within` meaningful | Moderate | No |
| S5 | Non-literal head-number discrimination | Narrow | Low | No |
| S10 | Encoding profile declaration | Valuable for constrained codegen | Moderate | No — backend flag |

S2 and S3 are the two where a WG determination could invalidate work, because
they change what the generated matcher must do, not merely how well it does it.
Both are therefore scheduled late (Phase 4), after the IR and the sound passes
are in place, and both are implemented behind a policy enum so the alternative
can be selected rather than rewritten:

```rust
pub struct MatchPolicy {
    pub map:   MapPolicy,    // Greedy | Search
    pub occur: OccurPolicy,  // Greedy | Lazy | Language
}
```

That enum is the hedge. It costs little, it makes the ambiguity explicit in the
code rather than implicit in one chosen reading, and it lets us *measure* how
often the policies disagree on real schemas — which is the most useful thing we
can bring to the WG discussion.

---

## 13. Deliverable: the IR specification

The end state includes a document describing the IR in enough detail to serve as
an Informational RFC: a documented compilation target for CDDL, such that an
independent implementation could consume our serialized IR, or produce IR that
our backends consume.

This is not a write-up to be done afterwards. It imposes requirements on the
design now:

1. **Implementation-independent description.** No Rust types in the normative
   text. Node kinds, fields, and well-formedness conditions described abstractly,
   with the Rust definitions as a non-normative appendix. §7.2's enums are
   therefore written to be describable without reference to Rust's representation
   — no trait objects, no closures, no `Box<dyn …>` anywhere in the IR.
2. **A normative wire format.** §7.5's CBOR encoding, with the IR's own schema
   given in CDDL. Self-hosting: `tps_cddl` validating its own IR schema is a test
   we get for free and a worked example for the document.
3. **Per-node matching semantics, traceable to RFC 8610.** For every node kind, a
   statement of what data items it matches and a citation to the Appendix C text
   it derives from. This is the core of the document's value and the reason
   Section 5 exists in this design doc — it is the skeleton of that chapter.
4. **A stated lowering relation.** For each AST construct, the IR it lowers to,
   with the argument for semantics preservation (resting on Appendix C's
   name-substitution sentence). An independent implementer needs this to produce
   conformant IR.
5. **Explicit statement of every under-determination.** Wherever the IR had to
   pick a reading of an ambiguous normative text, the document must say so, name
   the options, and state which was chosen. Section 12 is the draft of that
   chapter. An Informational RFC that documents *where the language is ambiguous*
   is arguably more valuable to the WG than one that documents our IR.
6. **Versioning from the first commit.** IR version in the header, changes
   recorded, so the document can describe a stable version rather than a moving
   target.
7. **Conformance language discipline.** Keep RFC 2119 keywords out of the design
   doc and the code comments, but structure the IR's invariants as checkable
   conditions from the start, so they can be lifted into normative statements
   without re-deriving them.

A practical consequence: the IR's well-formedness conditions should be
implemented as a `Schema::validate()` self-check, run in tests after every pass.
Those conditions become the document's well-formedness section verbatim, and the
self-check keeps the document honest as the implementation evolves.

---

## 14. Implementation phases

Each phase ends with a gate. The gates matter more than the phases: this work
replaces the middle of a 16.5k-line crate with five existing consumers, and the
existing test suite (`rfc_examples.rs` 949 lines, plus `cli.rs`, `lib_api.rs`,
`modules.rs`, `feature_manifest.rs`) is what makes that safe rather than
reckless. Those tests pin behaviour at the boundary while the middle is replaced.

### Phase 1 — IR and lowering, no consumers ✅

Build `ir::{Schema, Node, Group, Entry, Facts}`, passes L1–L7, A1, and
`Schema::validate()`. Nothing consumes the IR yet; the AST path stays live and
authoritative.

**Gate:** every schema in the test corpus lowers without error or diagnostic
regression; `Schema::validate()` passes after each pass; round-trip through
`ir::serialise` is identity.

**Status: met.** `src/ir/` implements L1–L7, A1, `Schema::validate`, and
`ir::serialise`. `Lowerer::run` calls `validate(Strictness::Handles)` between
every pass under `debug_assertions`, so a debug test run *is* the self-check.
`tests/ir_lowering.rs` lowers every `.cddl` file shipped with the crate plus an
inline corpus covering each construct in RFC 8610, RFC 9165, and RFC 9682, and
asserts for each that lowering does not panic, that `Strictness::Lowered`
reports no violations, and that `to_bytes`/`from_bytes` returns an equal schema
from identical bytes. The AST path remains live and authoritative; nothing
consumes the IR yet.

Two results worth carrying forward. First, the self-check earns its keep only
if it never fires on legal input: an early version asserted that every `Occur`
was satisfiable, but RFC 8610 §3.2's grammar admits `3*2`, so a debug build
would have panicked on a schema the parser accepts. An unsatisfiable occurrence
is a representable, meaningful thing — an entry that matches nothing, exactly
like an empty type choice — and telling the author it is pointless is a
diagnostic, not a structural invariant. Second, scaffolding invariants have to
be stated over *reachable* nodes (§7.2), or every in-place rewrite and every
retained generic template becomes a violation.

### Phase 2 — Table-driven interpreter, differential-tested ✅

Implement `ir::interp` for CBOR. Run it *alongside* `cbor_check` on every corpus
input and assert the verdicts agree.

**Gate:** zero verdict disagreements on the corpus. Where they disagree, each one
is adjudicated against RFC 8610 Appendix C and recorded — several will be the
greedy-vs-search (S2) and occurrence-order (S3) cases, and those become the
measurements we take to the WG. This phase is where `MatchPolicy` earns its
place.

This is the critical gate. It establishes an equivalence oracle before any
code-generation work depends on the IR.

**Status: met.** `src/ir/interp.rs` matches CBOR against a `Schema` under any of
the four `MatchPolicy` combinations. `tests/ir_differential.rs` crosses 144
schemas against 81 hand-encoded CBOR inputs and compares every resulting verdict
against `cbor_check`: **11664 pairs compared, none skipped as undecided, and
every disagreement adjudicated.**

**The gate now holds at 7 disagreeing pairs over 2 schemas, and both are open
readings.** Every disagreement that was a *defect in `cbor_check`* has been
fixed: `DEVIATIONS` lists no `OracleDefect` schema, and the gate asserts that
both ways, so an entry cannot be left behind by a fix nor a regression land
unlisted.

The last five entries came off together, on the fix for `CBOR_CHECK_DEFECTS.md`
D6, D10, D11 and D12 — one defect in four shapes. What they were:

| Construct | `cbor_check` then | RFC |
|---|---|---|
| `[* (int, int)]` against `[1]` | matches | §3.2: the group repeats as a unit |
| `[+ (int // tstr)]` against `[1, 2]` | mismatch | §3.2: each repetition chooses independently |
| `{0 => int, ? g}`, `g = (1 => int, 2 => int)`, against `{0:0, 1:1}` | matches | §3.2: `? g` is all of `g` or none of it |
| `{0 => int, g}`, `g = ((1 => int, ? 2 => int) // (3 => int))`, against `{0:0, 3:1}` | mismatch | §2.2.2.2: a spliced group offers every arm |
| `{0 => int, * $$ext}` with two two-entry `//=` plugs, against half of one plug | matches | §3.9 with §3.2: each repetition is a whole arm of the choice |

All five had one cause, and it is the one L5 was designed around: a flat
`Vec<GrpEnt>` cannot say "repeat these entries together, choosing an arm each
time". `ast::GroupNode` now keeps the group — `Group { occur, arms }` — and both
matchers run the occurrence loop over it, choosing an arm per repetition. The
rewrite is recursive but deliberately *not* a search: a node consumes as much as
it can and a count is never retried lower, so `src/semantics.rs` still reports
`ONE_PASS (greedy, committed)` and S2 and S3 below are still open in the same
terms. Only the unit of repetition changed, which is why the two `OpenReading`
entries survived a change to occurrence handling.

Four Appendix D rows stood here until D9 was fixed — `tdate` against
`1(1363896240)`, `biguint` against `2("x")`, `decfrac` reported as an undefined
rule, and `uri` rejecting `32("http://a.com")` while accepting a bare `tstr`.
Twenty of the table's schemas were that one defect, and they had joined it all at
once in sub-phase 10.3b without a line of `cbor_check` changing: the corpus had
tested `#6.0(tstr)` and never `tdate`, so a second copy of Appendix D sat
unexercised. Agreement on a construct's `#`-spelling says nothing about its
prelude name.

They are recorded rather than fixed here on purpose: `cbor_check` is the oracle
the rest of the crate's tests are written against, and changing an oracle and
the thing it measures in one step measures nothing. Phase 6 retires it, and
`CBOR_CHECK_DEFECTS.md` writes each defect up with its reproducer so the fix can
be made independently of this work.

All twelve have since been dealt with in place rather than deferred. Nine are
taken in turn below; D6, D10 and D12 came off together with D11's residue, as
recorded above. The first is instructive. D3, `~` unwrapping, was not merely mis-implemented in `cbor_check`:
RFC 8610 §3.7's `~` is two-valued, the whole crate had only ever read it as the
group case, and the IR and this document encoded the same single-valued reading.
So `interp` was wrong about it too — differently, by rejecting §3.7's own
`field4: ~time` as an error on valid CDDL — which is exactly the class of defect
a differential test between two implementations cannot see. It surfaced instead
when `draft-ietf-rats-epoch-markers` turned out to be uncheckable rather than
checked, and the two stale `DEVIATIONS` entries are what confirmed the fix. The
general lesson: agreement between the two matchers bounds implementation error,
not specification error.

The second, D5, was fixed because it stood in front of another defect rather
than because it was urgent on its own. `cbor_check` forgave every unclaimed map
pair whenever *any* unbounded type-keyed entry existed anywhere in the group, so
`{* tstr => int}` matched `{1: 1}` — Appendix C requires every pair to be
accounted for, and a wildcard accounts for the keys its own key type accepts and
no others. It mattered first because §3.5.4's cut example, D4, is a map with a
wildcard in it: with D5 in place a correct cut would still have let `{1: 1}`
through, so D4 could not be demonstrated fixed. The fix was to delete the
group-wide flag and report per pair, which took 33 disagreeing pairs and two
schemas off the table above.

The third was D4 itself, immediately after, and it is the cheapest of the three:
`cbor_check` computed each map entry's `key_matches` and then, on a value
failure, moved on to let a later entry claim the pair — correct for a cut-free
`=>` entry and wrong for every other kind, since §3.5.4 locks the pair in on the
key match alone and the `:` shortcut carries the cut by construction. Reading
the cut flag and taking the pair out of the pool is the whole change. It moved
the gate by a single pair and a single schema, which is the measure of how much
of its reproducer D5 had already accounted for.

The fourth is D1, the two rows this table has just lost. `cbor_check` reduced a
range's bounds and the data item to `f64` and compared the magnitudes, which is
precisely the representation that erases §2.2.2.1's distinction between "only
integers match" and "only floats match". The fix carries each bound's class —
through the alias chain, since `byte = 0..max-byte` is an integer range with
nothing at the use site to say so — and refuses the comparison across classes;
mixed bounds, which §2.2.2.1 calls NOT DEFINED, match nothing, as `interp` has
always had them. Holding integers as `i128` rather than `f64` fell out of the
same change and fixes a second, quieter error: `9223372036854775806` and
`...807` are the same `f64`, so an exclusive range ending at the second used to
exclude the first. Eleven disagreeing pairs and four schemas came off the table.

The fifth is D2, the row this table has just lost, and it is the largest single
movement in the gate's history: one schema, eighty disagreeing pairs. `&group`
was half-implemented. The inline `&( ... )` form walked the group and offered
its values as a choice; the named `&groupname` form had an empty match arm, so
it imposed no constraint whatever and `a = &b` matched a map, a tag and `null`
alike. One schema, but eighty of the eighty-one inputs disagreed on it, which is
what an unconstrained type does to a differential measurement. The fix resolves the name — every rule of it, since §3.9's `//=`
builds one group from several statements, and every group choice of each, since
`&b` with `b = (1 // 2)` enumerates both arms — and sends both spellings through
one walk. That walk now also descends into a nested group, because §2.2.2.2's own
`extended-color = &(basecolors, orange: 8, ...)` is written that way, and
`basecolors` arrives as a bare typename rather than as a group reference: the
grammar's `type` alternative preempts `groupname`, the same disambiguation
`ast::resolve_map_group` makes for a spliced inclusion. A name that denotes no
group — a type rule, or an unplugged socket — enumerates no values and so
matches none, which is the reading `ir::splice` already took for
`& $$unplugged-socket`.

The sixth is D7, `.size`, and it is the one where the fix was mostly a matter of
reading §3.8.1 for what it does *not* define. `.size` is a length on text and
byte strings, and on an unsigned integer it is a *value* range -- `uint .size N`
is "equivalent to `0...BYTES_N`, where BYTES_N == 256**N", stated there as
explicitly "not a representation constraint". `cbor_check` had no integer arm at
all, so `uint .size 3` constrained nothing and `.size` on a uint was the empty
check this table's lost row records; it did, on the other hand, have array and
map arms measuring the element count, which §3.8.1 defines `.size` on neither of
and `interp` leaves alone. So the fix both added a case and removed two. The
range form needed its own reading, since each byte count in `uint .size (1..3)`
denotes a value range of its own and the item need only fit one of them: the
widest bound decides, and the lower contributes nothing because every
`0...256**N` contains zero. Two schemas and three disagreeing pairs.

The seventh is D8, the row this table has just lost, and it is the one whose
fix is a *narrowing* of a guard rather than the addition of a check.
`cbor_check` held a set of the rule names currently on its call stack and, on
re-entering one, returned without recording a mismatch -- which in a matcher
with no third verdict means "matches". So `a = [any, * a]` left every element
under the recursive reference unchecked, while the non-recursive
`a = [any, * tstr]` rejected `[1, 2]` correctly. The guard was conflating two
things: recursion that descends into the data, which terminates on its own
because each level consumes a container, and recursion at the same data
position (`a = a / int`), which is the real hazard. Keying the set on
`(name, span)` separates them, and the span was already threaded through every
matcher. Two consequences worth recording. A tripped guard now records a
mismatch, because a cycle that cannot be decided must not validate everything;
and map *keys*, which were probed at a placeholder span, had to be given their
real ones, since two different keys sharing a position would have read as a
cycle that is not there. Two schemas and twelve disagreeing pairs.

The eighth is D11, and it was fixed in two steps, which is the more interesting
result, because what stopped the first step is the representation this whole IR
exists to replace. §3.9 makes a socket's `//=` plugs a group choice;
`ast::expand_group_name` concatenated them. Returning one entry list per plug,
and letting the matchers try each, fixed that wherever the splice occurs **at
most once** — `$$ext`, `? $$ext` — and that is as far as a flat entry list goes.
Under `* $$ext` the occurrence is zero or more *complete repetitions of the
choice*, so one of each plug matches; offering the plugs as alternatives there
would have rejected data both matchers accept, because no flat list of entries
can say "n complete repetitions of a choice". The concatenation was therefore
kept under a repeating splice, deliberately, and what remained wrong under it
was `promote_optional` making entries optional one at a time instead of one
repetition at a time — D12's error, not D11's. So D11's residue, D6 and D12
reduced to one requirement, and it was exactly L5's: an occurrence matched over
a group rather than flattened into its members. The second step supplied it.
`ast::GroupNode` replaced the flat `Vec<GrpEnt>` with `Entry` or
`Group { occur, arms }`, the flatteners became `resolve_map_group` /
`resolve_array_group`, and both matchers now run the occurrence loop over a
group, choosing an arm per repetition. That is what makes `* $$ext` with two
two-entry plugs discriminate three ways at once — one of each plug matches, one
entry from each does not, half of one plug does not — which neither a
concatenation nor a single choice can do. One schema and three disagreeing
pairs came off the gate on the first step; the remaining four `* $$ext` pairs,
and D6's and D12's with them, came off on the second.

The ninth is D9, and it is the only one whose fix is a *deletion*. `cbor_check`
resolved every prelude name through a hand-written table, and the tag-based half
of that table was a second copy of Appendix D — wrong in three independent
directions at once: it checked a tag's number and never its content (`tdate` and
`time` shared an arm, so each accepted the other's tag), omitted seven names
entirely so that `a = decfrac` was reported as an `undefined rule` by the same
binary whose validator had just declared the schema well-formed, and held the
tagged *content* type for seven more, so `uri` rejected `32("…")` and accepted a
bare `"…"`. Nothing replaced it. `validator::PRELUDE` already carries Appendix D
verbatim and `prelude_ast()` already parses it once per process, so
`match_rule_name_inner` now falls back to those rules and each name brings its
content type with it. Two things were worth settling. The fallback went into a
new `resolve_rules` rather than into `find_rules`, because `find_rules` feeds
`TraceEvent::span` and a prelude rule's span points into `PRELUDE`, which would
have had the trace view highlight an unrelated range of the *user's* file. And
the table's first half — the names Appendix D itself writes as a bare `#N` or
`#7.N` — is kept, documented as a fast path and not as a definition, because
there is no second reading of `uint = #0` to diverge from. Twenty schemas and
fifty-nine disagreeing pairs, the largest movement in the gate's history after
D2's and by far the cheapest: Appendix D is a CDDL document, not prose, and an
engine that reads it has nothing left to decide.

Three further defects — **D10, D11 and D12**, all in group *splicing* — arrived
the same way, out of the `draft-ietf-rats-corim-12` review rather than out of
this corpus, and they sharpen the lesson in a second direction. Agreement here
also bounds nothing about constructs the corpus does not contain in a form that
*distinguishes* the readings. The corpus had group sockets, and they agreed; but
every one of them had a single plug of a single entry, which is the one shape in
which a group choice and a concatenation are the same thing.

They are in the corpus now — the last three rows of the table above, six schemas
and twelve inputs, added in one change *before* any attempt to fix them, so that
the fix has a gate rather than a document. Two things about that addition are
worth recording, because both were open questions when it was costed:

* The twelve new inputs produced no ***unadjudicated*** disagreement on the 138
  schemas that were already there. They did add 44 disagreeing pairs on existing
  schemas — but every one falls on a schema already in `DEVIATIONS`, 42 on
  listed `cbor_check` defects and 2 more `[* int, int]` pairs on the S3 open
  reading, which is why the S3 count below moved from 5 to 7. So the
  adjudication load that was expected to make this its own change — fresh
  judgements against RFC 8610, one per newly disagreeing schema — was zero. That
  is a fact about the existing corpus: its schemas were written tight enough
  that a map keyed `0..4` or an array led by `0` has nothing new to say to them,
  and a later batch of inputs need not be as quiet.
* All eleven new disagreeing pairs are on the six new schemas, and in every one
  `ir::interp` takes the RFC reading. The reproducer tables in
  `CBOR_CHECK_DEFECTS.md` were measured against `cbor_check` alone; they now
  have a second implementation behind their right-hand columns. All eleven have
  since gone — three on D11's first step, the other eight when `GroupNode`
  landed — and with them every `OracleDefect` entry in `DEVIATIONS`. That is
  the gate working as intended: it was a stale entry that reported each fix.

The remaining two schemas are the real open question, and they are the same
question twice. `[* int, int]` against `[1]`, `[1, 2]`, `[1, 2, 3]` and
`[1, -1]` is **S3**: `interp` under `MatchPolicy::RFC` reconsiders the
repetition count, `cbor_check` commits to the longest run. RFC 9052 §4.4's
`Sig_structure` against `["Signature1", h'', h'', h'']` is the same divergence
reached from a deployed specification rather than from a schema written to
provoke it — see "A specification in the field already depends on the answer"
below.

**The measurement this phase existed to produce**, over the 11664 decided pairs:

| Reading | Pairs it rejects that the RFC reading accepts | Share |
|---|---|---|
| `MapPolicy::Greedy` alone (S2) | 3 | 0.03% |
| `OccurPolicy::Committed` alone (S3) | 7 | 0.06% |
| `ONE_PASS` (both) | 10 | 0.09% |

(S3 gained two pairs when the group-splice inputs went in, both of them
`[* int, int]` against a new array rather than a new construct: the same schema
that carries the S3 question already, reached by two more inputs. The S2 cases
are unchanged.)

Small, and *not* confined to contrived schemas — which is the point worth taking
to the WG. The S2 cases are `{a: int, b: int}` and `{a: int, * tstr => any}`
against a map whose keys arrive in the other order, and `{b: int, a: int}`
against one whose keys arrive in alphabetical order. A one-pass decoder for
those schemas is correct on all the data an encoder that happens to share its
key order produces and silently wrong on the rest, which is the worst available
failure mode: the restriction is cheap to satisfy by accident and expensive to
discover.

**Scope note, added in sub-phase 10.3a.** These 11664 pairs are 144 hand-written
schemas against 81 hand-written inputs, and the schemas were written to provoke
the constructs under discussion. That makes the measurement sharp and makes its
sample small. `tps_cddl/ietf_corpus/` now holds 665 matchable schemas extracted
from 69 published RFCs and active drafts, and the `#[ignore]`d sweep in
`tests/ietf_corpus.rs` runs all four policies across every one of them. The
schema side of the measurement is therefore superseded in scope; the figures
above are not restated here because the input side is not. The 81 inputs were
written for these schemas and mostly fail to match an RFC schema for reasons no
policy is answerable for, so a divergence count over the corpus understates the
question rather than settling it. What the corpus does say, on two orders of
magnitude more real CDDL, is that **both** questions are reachable there: 2
divergent pairs on the occurrence axis (S3) and 24 on the map axis (S2). The
map-axis figure was 0 until the twelve inputs added for D10, D11 and D12
arrived, and all 24 are `COSE_Key` — a mandatory `1 => tstr / int` and a
trailing `* label => values` — against a map that presents key `0` first, where
Appendix C's reordering lets the wildcard take it and an order-following reading
will not. That the figure moved on inputs written for an unrelated defect is
the point: these counts measure which inputs are present, not which questions
matter. Closing the gap needs CBOR inputs generated per corpus schema;
`CORPUS_FINDINGS.md` records that as the prerequisite for putting a number in
front of the WG for S2 and S3.

#### A specification in the field already depends on the answer

The S3 count would be easy to dismiss as an artefact of `[* int, int]`, a schema
nobody writes. So the corpus carries RFC 9052 §4.4's `Sig_structure` verbatim,
which is the same divergence in a document that signs things:

```cddl
Sig_structure = [
    context : "Signature" / "Signature1",
    body_protected : empty_or_serialized_map,
    ? sign_protected : empty_or_serialized_map,
    external_aad : bstr,
    payload : bstr
]
empty_or_serialized_map = bstr .cbor header_map / bstr .size 0
```

The optional element is in the *middle*, and its type overlaps the type of the
element after it: `h''` satisfies both `empty_or_serialized_map` (via
`bstr .size 0`) and `external_aad`. So on the four-element
`["Signature1", h'', h'', h'']` — the `COSE_Sign1` shape, where
`sign_protected` is absent — a matcher that consumes the optional element
because it *can* is then one element short, and the only way to accept is to
give it back. Measured: `MatchPolicy::RFC` matches, `ONE_PASS` does not, both
verdicts exact, so this is a policy divergence and not an undecided case.

What makes it more than a curiosity is where the two shapes come from. RFC 9052
says `sign_protected` "is omitted for the `COSE_Sign1` signature structure" — a
correlation between element 2's presence and element 0's value that the CDDL
cannot express, so the schema admits both and the matcher must disambiguate by
length. A one-pass verifier generated from this fragment therefore **accepts
every multi-signer `COSE_Sign` and rejects every `COSE_Sign1`**, data-dependently
and on the signature-verification path. If S3 is settled towards commitment, a
generated verifier is only safe here when the generator is also required to
report that it cannot implement the schema — which is an argument for making the
S3 answer part of the IR rather than part of each back end.

Five results worth carrying forward.

First, **the two occurrence readings are two algorithms, not one algorithm with a
flag.** An automaton tracking its whole reachable state set accepts exactly when
*some* expansion works — that *is* `Backtrack`, with no search written anywhere.
Committing to the longest run is a different traversal that no amount of
state-set bookkeeping expresses. Writing both is also the right shape for later
phases, because the committed engine is what code generation will emit.

Second, **the `MatchPolicy` lattice has to be checked for monotonicity, not
assumed.** The test asserts that every narrower reading only ever rejects what
the RFC reading accepts. That assertion found a real bug: the committed engine
initially ignored `cut`, which made `ONE_PASS` accept `{"a": "x"}` against
`{? a: int, * tstr => any}` where the RFC reading correctly rejects it. A
narrower policy that accepts *more* is not a policy difference, it is a defect
wearing one as a disguise.

Third, **`cut` is not on either policy axis.** §3.5.4 states it outright, so
both engines honour it; only how far the commitment propagates is open. The
reading taken is in S2 below.

Fourth, **a caveat must be reachable or it is a lie.** An early version recorded
`Caveat::OccurrenceBeyondInput` whenever an occurrence's lower bound exceeded the
available items, which made `[2* int]` against `[]` an undecided verdict when it
is plainly a mismatch. The question is whether the repeated group can match
*nothing*: if it cannot, the bound is unsatisfiable and the answer is exact; if
it can, the surplus repetitions are free and capping the unrolling is also
exact. `interp::nullable_entry` decides it, and the caveat now fires only when
that question itself runs past the recursion limit. `tests/ir_differential.rs`
asserts both directions — every construct the matcher cannot enforce reports a
caveat, and no schema in the corpus reports one — which is what makes the
differential comparison honest in the first place.

Fifth, **S3 has a syntactic signature**, and both corpus schemas that exhibit it
have it: a variable-count entry (`*`, `+`, `?`) followed in the same group by an
entry whose first set it overlaps. Nothing else in 144 schemas diverges on
`OccurPolicy`. That is what O7 should test for, and it means a generator can
identify in advance the schemas on which the S3 answer changes its output
instead of discovering it per input. The signature is only a *necessary*
condition, though — the corpus establishes that much and no more. Whether the
overlap is actually reachable at the boundary the greedy run stops at depends on
the occurrence bounds and on the input length, so the analysis bounds the
affected set rather than deciding it, and a generator keying on it has to fall
back to the backtracking engine, not to a rejection.

### Phase 3 — Analyses and sound optimizations ✅

A2–A6, O1, O2, O4, O8, O9, O10. All of these preserve semantics regardless of
the S1/S2/S3 determinations.

**Gate:** interpreter verdicts unchanged from Phase 2 with every pass enabled and
with each individually disabled (pass-isolation testing). Met by
`tests/ir_optimize.rs`, over the corpus the differential gate uses — the two
share `tests/corpus`, so a construct added for one strengthens both. With every
pass on the gate runs under all four `MatchPolicy` readings; the pass-isolation
half runs each of the six passes alone and each one removed, twelve
configurations, under `MatchPolicy::RFC`.

#### "Unchanged" has to mean "unchanged where Phase 2 decided"

A verdict from `ir::interp` is either a decision or an upper bound, and
optimization is *allowed to improve a bound* — indeed O1 exists to. A `.plus`
whose operands the interpreter cannot evaluate carries `Caveat::ComputedLiteral`
before folding and is an ordinary literal afterwards; a `.feature` resolved
against a disabled manifest loses `Caveat::UnsupportedControl`. So the gate
skips pairs whose unoptimized verdict was not exact, and over the remaining
~4900 requires the optimized verdict to be exact *and* equal. The direction that
would be a bug is the one checked: a pair Phase 2 decided must still be decided,
and decided the same way. A pass that turned a decision back into a bound would
be hiding a rewrite it could not justify.

#### Two rewrites that look sound and are not

Both are recorded in `src/ir/optimize.rs` because the gate found neither — they
were reasoned out before being written, and the corpus does not contain the
shapes that expose them.

* **Dropping an unsatisfiable optional entry that carries a cut.** In
  `{? a: <unsatisfiable> ^, * tstr => any}` the entry matches nothing, so
  removing it looks free. It is not: §3.5.4's cut is what makes `{"a": 1}` a
  *mismatch*, by refusing to let the wildcard take the pair. Remove the entry
  and the map matches. `prune_group_entries` therefore requires `!entry.cut` —
  which also means a bareword member key is never removable, because §3.5.4
  gives `a:` an implied cut.
* **Hash-consing two group choices that differ only in `Entry::prov`.** The
  decoded shapes are identical; the diagnostics are not. O9's equality includes
  provenance, so the counters `groups_shared` and `choices_shared` are
  structurally zero for any single-file schema. That is the intended behaviour
  and the gate deliberately does not assert them nonzero.

#### What the passes buy

Over the corpus, the reachable node count from the root rule falls from 600 to
353 — 41% — and no schema grows. The measure is *reachable* nodes rather than
arena length because the passes redirect handles rather than compacting the
arenas; nothing is freed until a serialize/deserialize round trip, so arena
length would report no progress at all. `reachable_nodes_fall_across_the_whole_corpus`
prints the figure.

Four results worth carrying forward.

First, **O1 must be the first pass in the round.** Folding a computed literal is
what gives A2 and A3 something to narrow, and every later pass reads their
output: an unfolded `.cat` is a node whose first set is `FirstSet::Any`, which
makes every disjointness test fail and every dead branch look live.

Second, **a pass's "did anything change?" answer has to mean what the driver
thinks it means.** O9 redirects handles rather than rebuilding the arenas, so
the orphaned duplicates remain and recomputing the representative maps yields
the same non-identity maps forever. Reporting "the maps are not the identity" as
progress made the driver hit `max_rounds` on every schema containing two equal
subtrees. It now counts *applied* edits. The gate's
`the_optimizer_reaches_a_fixpoint_within_its_round_budget` is what fails if that
regresses, even though the result is still correct — a compiler that silently
stops optimizing at a round cap is one whose cost model nobody can read.

Third, **O4 must decline to empty a container.** A group with no choices is
`Group::nothing()`, which matches the *empty sequence* — so removing the last
group choice converts "matches nothing" into "matches everything of length
zero". The same applies to a type choice with no arms, except there the empty
choice *is* the canonical empty type, which is why `resolve_features` uses it
for a disabled feature and `prune_choice_arms` refuses to produce it.

Fourth, **the serialized form had to learn the facts rather than recompute
them.** An un-analysed schema is a representable state, so a format that
recomputed on load could not round-trip one. `VERSION` is now 2, and
`an_optimized_schema_round_trips_through_the_binary_form` exercises the case
that matters: facts computed, invalidated by a rewrite, and recomputed.

No new WG question emerged from this phase. The one candidate — RFC 9165
Figure 4 showing byte-string quoting for a `.det` whose target is the text
string `"oid"` — resolves from RFC 8610's grammar, since `SCHAR` excludes %x0A
and a text literal therefore cannot be written across lines while `BCHAR` admits
CRLF. The quoting in the figure is a notational necessity, and §2.2's "the
result of the operation has the same type as the target" stands unqualified.
`constant_folding_follows_rfc_9165` reproduces Figure 3 → Figure 4 exactly, as a
text string.

### Phase 4 — Determinization

O3, O5, O6, O7. The passes affected by the open standards questions.

**Gate:** verdicts unchanged under `MatchPolicy` matching Phase 2's; a report of
how many corpus schemas are fully discriminable, and for those that are not,
which arms overlap. That report is deliverable input to S1.

**The report is delivered** as [`S1_DISCRIMINABILITY.md`](S1_DISCRIMINABILITY.md),
computed by `src/ir/discrim.rs` over the IETF corpus and gated by
`tests/ir_discrim.rs`. It is an analysis only: O5 itself is still blocked, since
emitting a `Dispatch` table means choosing a reading of S1 and baking it into
both the IR and its serialized form. See §12 S1, whose proposed default the
measurement revises.

### Phase 5 — Generators on the IR

Re-point `gen_decoder` and `gen_encoder` at the IR. Keep the existing generators
until the new ones pass.

**Gate:** generated code compiles for every corpus schema; `RuleKind::Unsupported`
emissions reach zero outside the explicitly scoped-out operators (G2); generated
decoders round-trip the existing codegen tests; `.text` size measured against
the current generators on `thumbv7em-none-eabi` (G3).

### Phase 6 — JSON checker and validator second stage

`json_check` onto the IR; IR-based diagnostics added to `validate`.

**Gate:** no diagnostic regressions; new diagnostics (non-discriminable choice,
non-terminating generic, empty intersection, group recursion) covered by tests.

### Phase 7 — The specification document

Write the IR specification per Section 13. Freeze IR version 1.

**Gate:** an independent reimplementation of `ir::serialise`'s reader, written
from the document alone, consumes our output. If that is too costly, the weaker
gate is that the document's CDDL schema for the IR validates every serialized IR
in the corpus — which `tps_cddl` can check itself.

---

## 15. Risks

| Risk | Severity | Mitigation |
|---|---|---|
| S2/S3 determined against our chosen reading | High | `MatchPolicy` enum; both readings implemented; Phase 2 measures disagreement rates |
| Differential testing finds many pre-existing `cbor_check` incompletenesses at once | Moderate | Expected, not a surprise — greedy map matching and unconsulted `cut` are known. Adjudicate each against Appendix C, fix forward, record as findings |
| DFA state explosion on heterogeneous `*` groups | Moderate | Bound the construction; fall back to NFA simulation above the bound. Exponential in theory, small in practice for real schemas |
| Provenance quality regresses, breaking TUI/IDE jump-to-error | Moderate | Arena insert requires provenance; a test asserts every corpus mismatch reports a span inside the source |
| Scope creep into `.abnf` / `.regexp` | Low | Explicitly out of scope (S7); codegen rejects, interpreter warns behind a flag |
| Two matchers (`cbor_check` + `ir::interp`) maintained in parallel too long | Moderate | Phase 2's gate is the decision point; delete `cbor_check` at Phase 6, not before and not after |
| `rustfmt`/CRLF churn across the crate | Low | This crate is CRLF with no `.gitattributes`; keep edits crate-local, never `cargo fmt --all` |

---

## 16. Open implementation questions (ours, not the WG's)

1. **Arena indices: `u32` or `u16`?** `u16` halves table size for flash
   deployment at a 65k-node ceiling. Probably `u32` with a `u16` serialization
   variant when the schema fits.
2. **Is `Facts` versioned alongside the IR, or recomputed on load?** Recomputing
   is simpler and keeps the wire format smaller; precomputing is the point of
   flash deployment. Likely: `MajorSet` and `Dispatch` tables serialized, the
   rest recomputed.
3. **Does `ir::interp` replace `cbor_check` or sit beside it permanently?**
   Phase 2 answers this with data. A table-driven matcher that is also the
   `no_std` deliverable is attractive enough that replacement is the expectation.
4. **Modules interaction.** `draft-ietf-cbor-cddl-modules-06` directives run
   before rules exist (RFC 9682 §3.1 permits empty files for exactly this
   reason). Lowering must therefore run after module resolution — confirm
   `modules::resolve_modules` produces a closed rule set, and whether "closed" is
   something the modules draft guarantees (related to S10's option (c)).
5. **`biguint`/`bignint`/`bigint` representation.** L6 must type these as
   tag-wrapped byte strings per Appendix D. The generated Rust type is then not
   `i64` — decide between a borrowed `&[u8]` with helper accessors and an
   optional big-integer dependency behind a feature. The former is the `no_std`
   answer.
6. **Where does `Dispatch::Ordered` buffering live?** A backtracking decoder on a
   constrained target needs either a restartable `tps_minicbor` decoder or a
   bounded rewind buffer. `tps_minicbor` has a `spans` feature that may already
   give us enough to rewind by offset — worth checking before designing anything.

---

## 17. References

| Reference | Location |
|---|---|
| RFC 8610 — CDDL | `specifications/rfc8610.txt` |
| RFC 9165 — CDDL control operators (`.plus`, `.cat`, `.det`, `.abnf`, `.abnfb`, `.feature`) | `specifications/rfc9165.txt` |
| RFC 9682 — CDDL updates (string literals, empty models, non-literal head numbers) | `specifications/rfc9682.txt` |
| draft-ietf-cbor-cddl-modules-06 | `tps_cddl/draft-ietf-cbor-cddl-modules-06.txt` |
| RFC 8949 — CBOR (deterministic encoding, §4.2) | — |
| Current architecture | `tps_cddl/DESIGN.md` |
| Phases 1–9 history | `tps_cddl/PLAN.md` |
| Modules notes | `tps_cddl/MODULES.md` |
| Known findings referenced in code comments | `CODE_REVIEW_CAMPAIGN.md` |
