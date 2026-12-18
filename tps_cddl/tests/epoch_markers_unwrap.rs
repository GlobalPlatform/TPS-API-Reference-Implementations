/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Regression test for RFC 8610 §3.7 `~`, against the document that found it.
//!
//! Reviewing `draft-ietf-rats-epoch-markers-09` with this crate reported five
//! rules — `timeMap`, `profiled-etime`, `TST-info-based-on-CBOR-time-tag`,
//! `TimeToken` and `epoclet` — as *unusable* rather than as valid or invalid,
//! because every one of them reaches `~time` or `~posix-time`. The draft's CDDL
//! is correct; the tool was wrong, in both of §3.7's two readings at once. D3 in
//! `CBOR_CHECK_DEFECTS.md` has the full account.
//!
//! The corpus in `tests/corpus/mod.rs` carries the constructs in isolation, and
//! the differential gate holds both matchers to them. This file is the other
//! half: the shapes as a deployed specification actually writes them, so that a
//! regression shows up against the artefact rather than against a reduction of
//! it. The distinction earned its keep once already — the defect was invisible
//! to a corpus of hand-written schemas because the *design* held the wrong
//! reading, so both matchers agreed and both were wrong.
//!
//! Both engines are checked. `cbor_check` is what every caller of the library
//! API, the CLI, the TUI and the IDE reaches; `ir::interp` is the second
//! implementation. A fix in one of them only is the failure mode this guards.

use tps_cddl::ir::interp::{self, MatchPolicy};
use tps_cddl::ir::{self, Schema, Strictness};
use tps_cddl::{Cddl, Config, Level, build_cddl, check_cbor, lex};

const FIXTURE: &str = include_str!("fixtures/epoch_markers_unwrap.cddl");

// ─── Harness ─────────────────────────────────────────────────────────────────

fn document() -> Cddl {
    build_cddl(lex(FIXTURE).unwrap_or_else(|e| panic!("lex failed: {e}")))
        .unwrap_or_else(|e| panic!("parse failed: {e}"))
}

fn lowered() -> Schema {
    let result = ir::lower(&document());
    let errors: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.level == Level::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "lowering a correct document reported errors: {errors:#?}"
    );
    let violations = result.schema.validate(Strictness::Lowered);
    assert!(
        violations.is_empty(),
        "no `~` may survive lowering: {violations:#?}"
    );
    result.schema
}

/// Both engines' verdicts for `cbor` against `root`, as `(cbor_check, interp)`.
///
/// Returned as a pair rather than asserted separately so that a failure names
/// which engine disagreed, which is the first thing to know.
fn verdicts(root: &str, cbor: &[u8]) -> (bool, bool) {
    let cddl = document();
    let mismatches = check_cbor(cbor, &cddl, Some(root), &Config::all())
        .unwrap_or_else(|e| panic!("{root}: cbor_check refused the input: {e}"));

    let schema = lowered();
    let rule = schema
        .lookup(root)
        .unwrap_or_else(|| panic!("no rule named `{root}`"));
    let outcome = interp::check_rule_with(&schema, rule, cbor, MatchPolicy::RFC)
        .unwrap_or_else(|e| panic!("{root}: interp refused the input: {e}"));
    // A caveat would mean the verdict is an upper bound rather than a decision,
    // which is the shape the original report complained about. Nothing in this
    // document should produce one.
    assert!(
        outcome.is_exact(),
        "{root}: the verdict is not a decision: {:?}",
        outcome.caveats
    );

    (mismatches.is_empty(), outcome.matched)
}

fn accepts(root: &str, cbor: &[u8], why: &str) {
    assert_eq!(
        verdicts(root, cbor),
        (true, true),
        "{root} must accept {why} (cbor_check, ir::interp)"
    );
}

fn rejects(root: &str, cbor: &[u8], why: &str) {
    assert_eq!(
        verdicts(root, cbor),
        (false, false),
        "{root} must reject {why} (cbor_check, ir::interp)"
    );
}

// ─── The document itself ─────────────────────────────────────────────────────

/// The whole point of the report: these rules must be *checkable*. Before the
/// fix, `cbor_check` reported a mismatch on every input for each of them and
/// lowering reported `~time` as an error on valid CDDL, so neither engine gave
/// a verdict a reader could act on.
#[test]
fn every_rule_that_uses_unwrap_is_checkable() {
    let schema = lowered();
    for root in ["timeMap", "profiled-etime", "TimeToken", "epoclet"] {
        assert!(
            schema.lookup(root).is_some(),
            "`{root}` must survive lowering as a matchable rule"
        );
    }
}

// ─── `~time` in a keyed map value: `timeMap` ─────────────────────────────────

// `1 => ~time` with the prelude's `time = #6.1(number)`, so the value is a
// bare number. `{1: 1363896240}`.
#[test]
fn time_map_accepts_an_untagged_timestamp() {
    accepts(
        "timeMap",
        &[0xa1, 0x01, 0x1a, 0x51, 0x4b, 0x67, 0xb0],
        "an untagged integer under key 1",
    );
}

// The same pair with tag 1 still on the value. `~` strips the tag from the
// *type*, so the tag must not be in the data — and this is the direction the
// old implementation demanded.
#[test]
fn time_map_rejects_a_tagged_timestamp() {
    rejects(
        "timeMap",
        &[0xa1, 0x01, 0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0],
        "`1(1363896240)`, because `~time` is `number` and not `time`",
    );
}

// `~time` is `#6.1(number)`'s content type, and §2.2.2.1's `number` admits
// floats, so a float timestamp matches. Worth pinning because resolving `~`
// through the prelude is what makes `number` rather than `int` the answer.
#[test]
fn time_map_accepts_a_float_timestamp() {
    accepts(
        "timeMap",
        &[0xa1, 0x01, 0xf9, 0x3c, 0x00],
        "a float under key 1, `time` being `#6.1(number)`",
    );
}

#[test]
fn time_map_rejects_a_non_numeric_timestamp() {
    rejects(
        "timeMap",
        &[0xa1, 0x01, 0x61, 0x61],
        "a text timestamp, which `number` excludes",
    );
}

// ─── `timeMap` behind a tag: `profiled-etime` ────────────────────────────────

// `#6.1001(timeMap)`: the outer tag is on the wire — it is `profiled-etime`'s
// own, not something `~` removed.
#[test]
fn profiled_etime_accepts_its_tagged_map() {
    accepts(
        "profiled-etime",
        &[
            0xd9, 0x03, 0xe9, // tag(1001)
            0xa1, 0x01, 0x1a, 0x51, 0x4b, 0x67, 0xb0, // {1: 1363896240}
        ],
        "tag 1001 wrapping a `timeMap`",
    );
}

// ─── `~posix-time` as an array element: `TimeToken` ──────────────────────────

// `[KeyID: bytes .size 1, Timestamp: ~posix-time, Pad: bytes .size (0..20)]`
// with `posix-time = #6.1(int)`, so the timestamp is a bare integer:
// `[h'01', 1363896240, h'']`.
#[test]
fn time_token_accepts_an_untagged_timestamp() {
    accepts(
        "TimeToken",
        &[
            0x83, // array(3)
            0x41, 0x01, // KeyID: h'01'
            0x1a, 0x51, 0x4b, 0x67, 0xb0, // Timestamp: 1363896240
            0x40, // Pad: h''
        ],
        "a three-element token whose timestamp carries no tag",
    );
}

#[test]
fn time_token_rejects_a_tagged_timestamp() {
    rejects(
        "TimeToken",
        &[
            0x83, 0x41, 0x01, //
            0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0, // Timestamp: 1(1363896240)
            0x40,
        ],
        "a timestamp still inside tag 1",
    );
}

// `posix-time = #6.1(int)`, so unlike `~time` this one does not admit a float.
// The two rules in the same document resolve to different types, which is what
// says the resolution follows the target rather than a fixed rule.
#[test]
fn time_token_rejects_a_float_timestamp() {
    rejects(
        "TimeToken",
        &[
            0x83, 0x41, 0x01, //
            0xf9, 0x3c, 0x00, // Timestamp: 1.0
            0x40,
        ],
        "a float, `posix-time` being `#6.1(int)` and not `#6.1(number)`",
    );
}

// ─── `TimeToken` nested in `epoclet` ─────────────────────────────────────────

// `epoclet = [TimeToken, AuthTag: bytes .size 32]`. `TimeToken` is a keyless
// entry naming a *type* rule, so it matches one element — an array — rather
// than splicing. The unwrap is two levels down, which is what the original
// report's chain through `epoclet` exercised.
#[test]
fn epoclet_accepts_a_token_and_a_tag() {
    let mut cbor = vec![
        0x82, // array(2)
        0x83, 0x41, 0x01, 0x1a, 0x51, 0x4b, 0x67, 0xb0, 0x40, // TimeToken
        0x58, 0x20, // AuthTag: bytes(32)
    ];
    cbor.extend(std::iter::repeat_n(0xab, 32));
    accepts("epoclet", &cbor, "a well-formed epoclet");
}

#[test]
fn epoclet_rejects_a_token_with_a_tagged_timestamp() {
    let mut cbor = vec![
        0x82, //
        0x83, 0x41, 0x01, 0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0, 0x40, //
        0x58, 0x20,
    ];
    cbor.extend(std::iter::repeat_n(0xab, 32));
    rejects("epoclet", &cbor, "a nested token whose timestamp is tagged");
}
