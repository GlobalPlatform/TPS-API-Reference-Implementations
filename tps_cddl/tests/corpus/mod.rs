/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The shared IR matching corpus: every schema, every input.
//!
//! Extracted from `ir_differential.rs` so that the Phase 3 optimizer gate
//! (`ir_optimize.rs`) measures itself against exactly the same corpus the
//! Phase 2 interpreter gate did. Two copies of a corpus is the failure mode
//! this avoids: a construct added to one gate and not the other weakens the
//! second one silently, and nothing in the build would say so.
#![allow(dead_code)]

// ─── Corpus ──────────────────────────────────────────────────────────────────

/// A schema, named by its entry rule.
pub struct Case {
    /// The entry rule, which is also the label in failure output.
    pub root: &'static str,
    pub src: &'static str,
}

/// One schema per construct whose matching semantics RFC 8610 defines.
///
/// Written so the first rule is the entry point, which is what both matchers
/// nominate by default; the name is repeated in `root` so a failure says which
/// schema rather than which array index.
pub const SCHEMAS: &[Case] = &[
    // Scalars and the prelude's major-type definitions.
    Case {
        root: "a",
        src: "a = uint",
    },
    Case {
        root: "a",
        src: "a = nint",
    },
    Case {
        root: "a",
        src: "a = int",
    },
    Case {
        root: "a",
        src: "a = bstr",
    },
    Case {
        root: "a",
        src: "a = tstr",
    },
    Case {
        root: "a",
        src: "a = bool",
    },
    Case {
        root: "a",
        src: "a = nil",
    },
    Case {
        root: "a",
        src: "a = any",
    },
    Case {
        root: "a",
        src: "a = float",
    },
    Case {
        root: "a",
        src: "a = float16",
    },
    Case {
        root: "a",
        src: "a = float32",
    },
    Case {
        root: "a",
        src: "a = float64",
    },
    Case {
        root: "a",
        src: "a = number",
    },
    Case {
        root: "a",
        src: "a = undefined",
    },
    // Major-type syntax, including RFC 8610's `#M.ai`.
    Case {
        root: "a",
        src: "a = #",
    },
    Case {
        root: "a",
        src: "a = #0",
    },
    Case {
        root: "a",
        src: "a = #1",
    },
    Case {
        root: "a",
        src: "a = #2",
    },
    Case {
        root: "a",
        src: "a = #3",
    },
    Case {
        root: "a",
        src: "a = #4",
    },
    Case {
        root: "a",
        src: "a = #5",
    },
    Case {
        root: "a",
        src: "a = #7",
    },
    Case {
        root: "a",
        src: "a = #7.25",
    },
    Case {
        root: "a",
        src: "a = #7.27",
    },
    Case {
        root: "a",
        src: "a = #6.0(tstr)",
    },
    Case {
        root: "a",
        src: "a = #6.2(bstr)",
    },
    Case {
        root: "a",
        src: "a = #6(any)",
    },
    // The tag-based half of Appendix D, by name rather than by `#6.n(...)`.
    //
    // These are here because they were *missing*, and the gap was structural:
    // `cbor_check` resolves prelude names through a hand-written table
    // (`cbor_check.rs:487`) while `ir::lower` lowers the prelude's actual CDDL
    // text (`validator.rs:22`), so the two agree on `#6.0(tstr)` and can still
    // disagree on `tdate`. Every schema above tests the first spelling; none
    // tested the second, and the table turned out to be wrong on all of them.
    // See D9 in `CBOR_CHECK_DEFECTS.md`.
    Case {
        root: "a",
        src: "a = tdate",
    },
    Case {
        root: "a",
        src: "a = time",
    },
    Case {
        root: "a",
        src: "a = biguint",
    },
    Case {
        root: "a",
        src: "a = bignint",
    },
    Case {
        root: "a",
        src: "a = bigint",
    },
    Case {
        root: "a",
        src: "a = integer",
    },
    Case {
        root: "a",
        src: "a = unsigned",
    },
    Case {
        root: "a",
        src: "a = decfrac",
    },
    Case {
        root: "a",
        src: "a = bigfloat",
    },
    Case {
        root: "a",
        src: "a = eb64url",
    },
    Case {
        root: "a",
        src: "a = eb64legacy",
    },
    Case {
        root: "a",
        src: "a = eb16",
    },
    Case {
        root: "a",
        src: "a = encoded-cbor",
    },
    Case {
        root: "a",
        src: "a = uri",
    },
    Case {
        root: "a",
        src: "a = b64url",
    },
    Case {
        root: "a",
        src: "a = b64legacy",
    },
    Case {
        root: "a",
        src: "a = regexp",
    },
    Case {
        root: "a",
        src: "a = mime-message",
    },
    Case {
        root: "a",
        src: "a = cbor-any",
    },
    // The two float aliases, which the same table omits entirely.
    Case {
        root: "a",
        src: "a = float16-32",
    },
    Case {
        root: "a",
        src: "a = float32-64",
    },
    // Literals.
    Case {
        root: "a",
        src: "a = 1",
    },
    Case {
        root: "a",
        src: "a = -1",
    },
    Case {
        root: "a",
        src: "a = 1.0",
    },
    Case {
        root: "a",
        src: "a = \"a\"",
    },
    Case {
        root: "a",
        src: "a = 'ab'",
    },
    Case {
        root: "a",
        src: "a = h''",
    },
    Case {
        root: "a",
        src: "a = true",
    },
    // Ranges.
    Case {
        root: "a",
        src: "a = 0..10",
    },
    Case {
        root: "a",
        src: "a = 0...10",
    },
    Case {
        root: "a",
        src: "a = -10..10",
    },
    Case {
        root: "a",
        src: "a = 0.0..2.0",
    },
    // Type choices, including the prelude's own.
    Case {
        root: "a",
        src: "a = int / tstr",
    },
    Case {
        root: "a",
        src: "a = 1 / 2 / 3",
    },
    Case {
        root: "a",
        src: "a = bigint",
    },
    Case {
        root: "a",
        src: "a = integer",
    },
    Case {
        root: "a",
        src: "a = unsigned",
    },
    // Arrays, with every occurrence shape.
    Case {
        root: "a",
        src: "a = []",
    },
    Case {
        root: "a",
        src: "a = [int]",
    },
    Case {
        root: "a",
        src: "a = [int, int]",
    },
    Case {
        root: "a",
        src: "a = [* int]",
    },
    Case {
        root: "a",
        src: "a = [+ int]",
    },
    Case {
        root: "a",
        src: "a = [? int]",
    },
    Case {
        root: "a",
        src: "a = [1*2 int]",
    },
    Case {
        root: "a",
        src: "a = [2* int]",
    },
    Case {
        root: "a",
        src: "a = [*3 int]",
    },
    Case {
        root: "a",
        src: "a = [int, * tstr]",
    },
    Case {
        root: "a",
        src: "a = [* int, int]",
    },
    Case {
        root: "a",
        src: "a = [* (int, int)]",
    },
    Case {
        root: "a",
        src: "a = [+ (int // tstr)]",
    },
    Case {
        root: "a",
        src: "a = [* any]",
    },
    Case {
        root: "a",
        src: "a = [[int], [int]]",
    },
    // A member key in an array position, which Appendix C satisfies with a
    // wildcard key.
    Case {
        root: "a",
        src: "a = [x: int, y: int]",
    },
    // Maps.
    Case {
        root: "a",
        src: "a = {}",
    },
    Case {
        root: "a",
        src: "a = {a: int}",
    },
    Case {
        root: "a",
        src: "a = {a: int, b: int}",
    },
    Case {
        root: "a",
        src: "a = {? a: int}",
    },
    Case {
        root: "a",
        src: "a = {* tstr => int}",
    },
    Case {
        root: "a",
        src: "a = {* tstr => any}",
    },
    Case {
        root: "a",
        src: "a = {a: int, * tstr => any}",
    },
    Case {
        root: "a",
        src: "a = {? \"a\" ^ => int, * tstr => any}",
    },
    Case {
        root: "a",
        src: "a = {b: int, a: int}",
    },
    Case {
        root: "a",
        src: "a = {(a: int) // (a: tstr)}",
    },
    Case {
        root: "a",
        src: "a = {1: int}",
    },
    // Group choices and references.
    Case {
        root: "a",
        src: "a = [(1, 2) // (3)]",
    },
    Case {
        root: "a",
        src: "a = [g]\ng = int",
    },
    Case {
        root: "a",
        src: "a = [g]\ng = (int, int)",
    },
    Case {
        root: "a",
        src: "a = {g}\ng = (x: int)",
    },
    // A spliced named group whose body is a group *choice*. §2.2.2.2 says the
    // enclosing container offers every arm, so which arm the data takes is the
    // data's business. Both forms are here because the map and the array are
    // matched by separate code paths, and a fix that reaches one need not reach
    // the other. The arms are deliberately of unequal length, so an arm cannot be
    // mistaken for a prefix of another: `CBOR_CHECK_DEFECTS.md` D10.
    Case {
        root: "a",
        src: SPLICED_GROUP_CHOICE_MAP,
    },
    Case {
        root: "b",
        src: SPLICED_GROUP_CHOICE_ARRAY,
    },
    // An occurrence indicator on a spliced named group. §3.2 makes the
    // occurrence apply to the group as a unit, so `? g` is all of `g` or none
    // of it and never half. Again in both containers, and `g` has two
    // mandatory members so that "half" is expressible: `CBOR_CHECK_DEFECTS.md`
    // D12.
    Case {
        root: "a",
        src: OPTIONAL_GROUP_SPLICE_MAP,
    },
    Case {
        root: "a",
        src: OPTIONAL_GROUP_SPLICE_ARRAY,
    },
    // Unwrap and enumeration.
    //
    // RFC 8610 §3.7's `~` is two-valued, and both values are here. Unwrapping
    // a map or an array yields a *group*, spliced into the enclosing map or
    // array; unwrapping a *tag* yields the tagged *type*, with no tag left on
    // the wire — the RFC's own example being `field4: ~time`, which is
    // `field4: number` because the prelude has `time = #6.1(number)`.
    Case {
        root: "a",
        src: "a = [~b]\nb = [int, int]",
    },
    Case {
        root: "a",
        src: "a = {~b}\nb = {x: int}",
    },
    // The group case where the splice is not the whole container, so an
    // implementation that merely matched `b` in place would differ.
    Case {
        root: "a",
        src: "a = [~b, bstr]\nb = [int, tstr]",
    },
    Case {
        root: "a",
        src: "a = {~b, c: int}\nb = {x: int}",
    },
    // The tag case: in a type position, as a keyed map value (the shape
    // `draft-ietf-rats-epoch-markers` writes as `1 => ~time`), as an array
    // element, through the prelude, and through an alias chain.
    Case {
        root: "a",
        src: "a = ~b\nb = #6.1(int)",
    },
    Case {
        root: "a",
        src: "a = ~time",
    },
    Case {
        root: "a",
        src: "a = {1 => ~time}",
    },
    Case {
        root: "a",
        src: "a = [~b]\nb = #6.1(int)",
    },
    Case {
        root: "a",
        src: "a = ~b\nb = c\nc = #6.1(int)",
    },
    // `~` of a `~`: `c` is a tag whose content is a tag, so `~b` strips the
    // outer tag and `~~c` strips both.
    Case {
        root: "a",
        src: "a = ~b\nb = ~c\nc = #6.1(#6.2(bstr))",
    },
    Case {
        root: "TimeToken",
        src: TIME_TOKEN,
    },
    // Unwraps that cannot be resolved. Both matchers must reject rather than
    // fall through to accepting anything: `~` of an array in a *type*
    // position has no group to splice into, and `~` of a type choice is the
    // open question recorded in `draft-jod-cbor-codegen`.
    Case {
        root: "a",
        src: "a = ~b\nb = [int, int]",
    },
    Case {
        root: "a",
        src: "a = ~b\nb = #6.111(bstr) / #6.112(bstr)",
    },
    Case {
        root: "a",
        src: "a = &b\nb = (x: 1, y: 2)",
    },
    // Generics.
    Case {
        root: "a",
        src: "a = p<int>\np<t> = [t]",
    },
    Case {
        root: "a",
        src: "a = p<int, tstr>\np<t, v> = [t, v]",
    },
    // Recursion.
    Case {
        root: "a",
        src: "a = [any, * a]",
    },
    Case {
        root: "a",
        src: "a = [* b]\nb = [* a]",
    },
    // Control operators that both matchers implement.
    Case {
        root: "a",
        src: "a = bstr .size 2",
    },
    Case {
        root: "a",
        src: "a = tstr .size 1",
    },
    Case {
        root: "a",
        src: "a = uint .size 1",
    },
    Case {
        root: "a",
        src: "a = uint .size 2",
    },
    Case {
        root: "a",
        src: "a = tstr .size (1..3)",
    },
    Case {
        root: "a",
        src: "a = uint .lt 10",
    },
    Case {
        root: "a",
        src: "a = uint .le 10",
    },
    Case {
        root: "a",
        src: "a = uint .gt 0",
    },
    Case {
        root: "a",
        src: "a = uint .ge 0",
    },
    Case {
        root: "a",
        src: "a = int .eq 1",
    },
    Case {
        root: "a",
        src: "a = int .ne 1",
    },
    // A range needs parentheses as a control operator's operand: the grammar
    // in RFC 8610 §2.2 puts `..` at a lower precedence than a control, so
    // `int .and 0..10` would read as `int .and 0` followed by `..10`.
    Case {
        root: "a",
        src: "a = int .and (0..10)",
    },
    Case {
        root: "a",
        src: "a = (1..5) .within int",
    },
    Case {
        root: "a",
        src: "a = uint .bits b\nb = &(r: 0, w: 1)",
    },
    Case {
        root: "a",
        src: "a = bstr .bits b\nb = &(r: 0, w: 1)",
    },
    Case {
        root: "a",
        src: "a = bstr .cbor [int, int]",
    },
    Case {
        root: "a",
        src: "a = bstr .cbor int",
    },
    Case {
        root: "a",
        src: "a = bstr .cborseq [* int]",
    },
    Case {
        root: "a",
        src: "a = {? b: int .default 0}",
    },
    // Sockets, plugged and not.
    Case {
        root: "a",
        src: "a = $s\n$s /= int\n$s /= tstr",
    },
    Case {
        root: "a",
        src: "a = {$$s}\n$$s //= (x: int)",
    },
    // A group socket with *two* plugs, which §3.9 makes a group choice between
    // them. The entry above has a single single-entry plug, and that is the one
    // shape in which a group choice and a concatenation are the same thing —
    // which is why it agrees in both matchers and why the corpus did not catch
    // this. Two plugs are needed to tell them apart, and both occurrence forms
    // are here because the defect changes direction between them: the
    // zero-permitting splice accepts a mixture of two arms, the mandatory one
    // rejects either arm presented alone. `CBOR_CHECK_DEFECTS.md` D11.
    Case {
        root: "a",
        src: TWO_PLUGS_UNDER_STAR,
    },
    Case {
        root: "a",
        src: TWO_PLUGS_MANDATORY,
    },
    Case {
        root: "a",
        src: "a = $unplugged",
    },
    Case {
        root: "a",
        src: "a = {$$unplugged}",
    },
    // RFC 8610 Appendix H.
    Case {
        root: "my-ast",
        src: "my-ast = tagged-pair / tagged-int\n\
              tagged-pair = #6.1234([a: int, b: int])\n\
              tagged-int = #6.1235(int)",
    },
    // RFC 9052 §4.4's `Sig_structure`, verbatim down to the member names,
    // with §4.4's `empty_or_serialized_map` and a closing `header_map` so the
    // schema stands alone. The one construct in the corpus that is both drawn
    // from a deployed specification and *requires* backtracking: the optional
    // third element's type overlaps the fourth's (both admit `h''`), so a
    // matcher that commits to consuming the optional element cannot then
    // satisfy `external_aad` and `payload`. A one-pass verifier built from
    // this fragment accepts multi-signer `COSE_Sign` and rejects every
    // `COSE_Sign1`, on the signature-verification path. See `S3` in
    // CDDL_IR_DESIGN.md §12.
    Case {
        root: "Sig_structure",
        src: SIG_STRUCTURE,
    },
];

/// `draft-ietf-rats-epoch-markers`' `TimeToken`, which is where the `~`
/// defect was found: a tag unwrapped into a keyed array element, so the
/// timestamp is a bare integer and not the `#6.1` the rule names.
pub const TIME_TOKEN: &str = "TimeToken = [\n\
     \x20   KeyID: bytes .size 1,\n\
     \x20   Timestamp: ~posix-time,\n\
     \x20   Pad: bytes .size (0..20)\n\
      ]\n\
      posix-time = #6.1(int)";

/// The source of the [`SCHEMAS`] entry above, named so that an adjudication
/// can refer to it without a second copy of the text to keep in step.
pub const SIG_STRUCTURE: &str = "Sig_structure = [\n\
     \x20   context : \"Signature\" / \"Signature1\",\n\
     \x20   body_protected : empty_or_serialized_map,\n\
     \x20   ? sign_protected : empty_or_serialized_map,\n\
     \x20   external_aad : bstr,\n\
     \x20   payload : bstr\n\
      ]\n\
      empty_or_serialized_map = bstr .cbor header_map / bstr .size 0\n\
      header_map = {* int => any}";

// The six group-splice schemas, named for the same reason `SIG_STRUCTURE` is:
// each is an adjudicated disagreement in `ir_differential.rs`'s `DEVIATIONS`,
// which matches a schema by its source text, so a second copy of the text would
// be a second thing to keep in step. Changing one of these strings changes
// which schema is adjudicated, which is exactly when you want the compiler
// involved rather than a silent miss.

/// `CBOR_CHECK_DEFECTS.md` D10 in a map: a named group spliced into a map,
/// whose body is a group choice. Arm 1 is `(1 => int, ? 2 => int)` and arm 2 is
/// `(3 => int)`.
pub const SPLICED_GROUP_CHOICE_MAP: &str =
    "a = { 0 => int, g }\ng = ((1 => int, ? 2 => int) // (3 => int))";

/// D10 in an array, which the array matcher walks by its own code path.
pub const SPLICED_GROUP_CHOICE_ARRAY: &str = "b = [ 0, h ]\nh = ((int, tstr) // (bool))";

/// `CBOR_CHECK_DEFECTS.md` D11 under a zero-permitting occurrence: two plugs on
/// one group socket, which §3.9 makes a group choice. Multi-entry plugs,
/// because a single-entry plug cannot distinguish a choice from a
/// concatenation.
pub const TWO_PLUGS_UNDER_STAR: &str = "a = { 0 => int, * $$ext }\n\
     $$ext //= (1 => int, 2 => int)\n\
     $$ext //= (3 => tstr, 4 => tstr)";

/// D11 under a mandatory splice, where the same defect inverts: a
/// concatenation of both plugs becomes mandatory, so either plug presented
/// alone — the only thing a group choice permits — is rejected.
pub const TWO_PLUGS_MANDATORY: &str =
    "a = { 0 => int, $$ext }\n$$ext //= (1 => int)\n$$ext //= (3 => tstr)";

/// `CBOR_CHECK_DEFECTS.md` D12 in a map: `? g` over a two-member group, so
/// "half a repetition" is expressible and must not match.
pub const OPTIONAL_GROUP_SPLICE_MAP: &str = "a = { 0 => int, ? g }\ng = (1 => int, 2 => int)";

/// D12 in an array.
pub const OPTIONAL_GROUP_SPLICE_ARRAY: &str = "a = [ 0, ? g ]\ng = (int, tstr)";

/// A CBOR data item, as hex, with a label for failure output.
///
/// Hand-encoded rather than generated: the point of the corpus is that the
/// bytes are inspectable, so a disagreement can be adjudicated against RFC
/// 8610 by reading the test file rather than by re-running a generator.
pub const INPUTS: &[(&str, &str)] = &[
    // Major type 0.
    ("0", "00"),
    ("1", "01"),
    ("10", "0a"),
    ("255", "18ff"),
    ("256", "190100"),
    ("65536", "1a00010000"),
    // Major type 1.
    ("-1", "20"),
    ("-10", "29"),
    ("-100", "3863"),
    // Major type 2.
    ("h''", "40"),
    ("h'0102'", "420102"),
    ("h'01020304'", "4401020304"),
    // A byte string whose content is itself CBOR, for `.cbor`.
    ("bstr([1,2])", "43820102"),
    // A byte string whose content is a CBOR sequence, for `.cborseq`.
    ("bstr(1 2)", "420102"),
    // Major type 3.
    ("\"\"", "60"),
    ("\"a\"", "6161"),
    ("\"b\"", "6162"),
    ("\"foo\"", "63666f6f"),
    // Major type 4.
    ("[]", "80"),
    ("[1]", "8101"),
    ("[1,2]", "820102"),
    ("[1,2,3]", "83010203"),
    ("[1,-1]", "820120"),
    ("[\"a\",\"b\"]", "8261616162"),
    ("[[1],[2]]", "8281018102"),
    ("[1,\"a\"]", "82016161"),
    // Arrays built around a leading `0` element, for the group-splice schemas
    // above: a whole repetition present, a whole repetition absent, and half a
    // repetition, which is the shape an occurrence on a group must reject.
    ("[0]", "8100"),
    ("[0,1]", "820001"),
    ("[0,1,\"a\"]", "8300016161"),
    ("[0,true]", "8200f5"),
    // Major type 5, including the same map in two key orders — the input that
    // separates `MapPolicy::Search` from `MapPolicy::Greedy`.
    ("{}", "a0"),
    ("{\"a\":1}", "a1616101"),
    ("{\"a\":1,\"b\":2}", "a2616101616202"),
    ("{\"b\":2,\"a\":1}", "a2616202616101"),
    ("{\"a\":\"foo\"}", "a1616163666f6f"),
    ("{1:1}", "a10101"),
    ("{\"x\":1}", "a1617801"),
    ("{\"x\":1,\"c\":2}", "a2617801616302"),
    // Maps built around small integer keys, for the group-splice schemas above.
    // Keys 0 to 4 rather than text keys because the constructs under test —
    // group choice, group socket, an occurrence on a spliced group — are all
    // about *which* entries of a group a map presents, and an integer key says
    // that in the shortest encoding. Each of these is a whole arm, a whole
    // repetition, a mixture of two arms, or a fragment of one.
    ("{0:0}", "a10000"),
    ("{0:0,1:1}", "a200000101"),
    ("{0:0,1:1,2:2}", "a3000001010202"),
    ("{0:0,3:1}", "a200000301"),
    ("{0:0,3:\"a\"}", "a20000036161"),
    ("{0:0,3:\"a\",4:\"a\"}", "a30000036161046161"),
    ("{0:0,1:1,4:\"a\"}", "a300000101046161"),
    ("{0:0,1:1,3:\"a\"}", "a300000101036161"),
    // The epoch-markers `timeMap` body: `1 => ~time`, so the value is an
    // untagged integer. `{1:1(1363896240)}` is the same pair *with* the tag
    // still on it, which `~` means must not match.
    ("{1:1363896240}", "a1011a514b67b0"),
    ("{1:1(1363896240)}", "a101c11a514b67b0"),
    // Major type 6.
    ("0(\"2013-03-21\")", "c06a323031332d30332d3231"),
    ("1(1363896240)", "c11a514b67b0"),
    ("2(h'0100')", "c2420100"),
    ("1234([1,2])", "d904d2820102"),
    ("1235(1)", "d904d301"),
    // Appendix D's other tags, so the prelude names above have something to
    // match. Each is the tag's own definition satisfied exactly, except where
    // noted.
    ("3(h'00')", "c34100"),
    ("4([0,1])", "c4820001"),
    ("5([0,1])", "c5820001"),
    ("21(1)", "d501"),
    ("22(1)", "d601"),
    ("23(1)", "d701"),
    ("24(h'a1')", "d81841a1"),
    ("32(\"http://a.com\")", "d8206c687474703a2f2f612e636f6d"),
    ("33(\"aa\")", "d8216161"),
    ("34(\"aa\")", "d8226161"),
    ("35(\"aa\")", "d8236161"),
    ("36(\"aa\")", "d8246161"),
    ("55799(1)", "d9d9f701"),
    // Appendix D says `biguint = #6.2(bstr)`, so a tag 2 over a text string
    // does not match it. The input exists because `cbor_check`'s prelude table
    // checks the tag number and never looks at the content.
    ("2(\"x\")", "c26178"),
    // `decfrac = #6.4([e10: int, m: integer])`, and `integer` includes the
    // bignums — so a tag-2 mantissa is in the type. This is the input behind
    // the `draft-ietf-cbor-serialization` finding: it is a *second* encoding of
    // `4([0,1])`, which that draft's preferred-plus serialization forbids and
    // CDDL cannot distinguish.
    ("4([0,2(h'01')])", "c48200c24101"),
    // A tag whose content is itself a tag, for `~` of a `~`.
    ("1(2(h'0100'))", "c1c2420100"),
    // The epoch-markers `TimeToken` body, whose timestamp is unwrapped and so
    // carries no tag of its own.
    ("[h'01',1363896240,h'']", "8341011a514b67b040"),
    // Major type 7.
    ("false", "f4"),
    ("true", "f5"),
    ("null", "f6"),
    ("undefined", "f7"),
    ("simple(16)", "f0"),
    ("1.0_f16", "f93c00"),
    ("1.0_f32", "fa3f800000"),
    ("1.0_f64", "fb3ff0000000000000"),
    ("NaN_f16", "f97e00"),
    // RFC 9052 §4.4 `Sig_structure` bodies: the four-element `COSE_Sign1`
    // shape, whose optional third element is absent, and the five-element
    // `COSE_Sign` shape, whose optional third element is present. The first
    // is what a matcher that consumes the optional element greedily gets
    // wrong; the second is what it gets right, which is why both are here.
    (
        "[\"Signature1\",h'',h'',h'']",
        "846a5369676e617475726531404040",
    ),
    (
        "[\"Signature\",h'',h'',h'',h'']",
        "85695369676e617475726540404040",
    ),
];

/// Decode a hex literal from [`INPUTS`].
pub fn hex(s: &str) -> Vec<u8> {
    assert!(s.len() % 2 == 0, "hex literal `{s}` has an odd length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex literal is hex"))
        .collect()
}
