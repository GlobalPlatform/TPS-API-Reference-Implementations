/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Scaling guard for a choice of similar one-element array types, against the
//! report that raised the question.
//!
//! A CBOR mailing-list report of 2026-11-26 described the Ruby `cddl` gem
//! taking >8 s on a 148-byte input against `fixtures/choice_of_arrays_scaling.cddl`,
//! and asked the list whether that cost "already follows from how CDDL choices
//! of similar array shapes are matched (so any faithful implementation should
//! expect a combinatorial blow-up)".
//!
//! It does not. The gem's own matcher is linear on that schema — its entry
//! counts are `11N+3` — and the blow-up is in a failure-diagnostic accumulator
//! that interpolates a copy of itself, 178 MB of it at N=5 for an input that
//! *validates*. Divergence 16 in `CDDL_STRESS_TEST.md` has the account.
//!
//! So there is nothing to fix here, and that is exactly why this file exists:
//! the answer we gave the list was that a conformant implementation does this
//! in linear time, and this is what holds us to it. The property is not
//! "fast" — it is that cost must not depend on *how many alternatives of a
//! choice fail before the matching one*, which is the specific thing the gem
//! got wrong and the specific thing a plausible refactor of choice matching
//! would break.
//!
//! Both engines are covered. `cbor_check` is what the library API, the CLI,
//! the TUI and the IDE reach; `ir::interp` is the second implementation. The
//! two are guarded differently because only one of them can be measured
//! without a clock — see `interp_stays_within_its_step_budget`.

use std::time::{Duration, Instant};

use tps_cddl::ir::interp::{self, MatchPolicy};
use tps_cddl::ir::{self, Schema, Strictness};
use tps_cddl::{Cddl, Config, Level, build_cddl, check_cbor, lex};

/// The reporter's schema, unmodified.
const FIXTURE: &str = include_str!("fixtures/choice_of_arrays_scaling.cddl");

/// The report's "control 2": the verbs folded into one array shape, so no
/// alternative ever fails before the matching one. Restated here rather than
/// kept as a fixture because it is a derivation of `FIXTURE` under test, not a
/// second artefact.
const FOLDED: &str = r#"
body = {
  "rules": [* rule]
}
rule = {
  "id": tstr,
  "action": action-expr
}
action-verb = "pass" / "accept" / "next" / "drop" / "block" / tstr
action-expr =
  [action-verb] /
  [tstr, * any]
"#;

/// `FIXTURE` with the alternative the data actually matches moved to the
/// front. Not from the report — it is the control that isolates *ordering*
/// from the size of the choice, which is what distinguishes "this choice is
/// expensive" from "failing an alternative is expensive".
const MATCHING_FIRST: &str = r#"
body = {
  "rules": [* rule]
}
rule = {
  "id": tstr,
  "action": action-expr
}
action-expr =
  ["drop"] /
  ["pass"] /
  ["accept"] /
  ["next"] /
  ["block"] /
  [tstr, * any]
"#;

// ─── Sizes ───────────────────────────────────────────────────────────────────

/// Small end of the scaling comparison. Large enough that the timed region
/// runs for milliseconds rather than microseconds, so scheduler noise cannot
/// dominate the ratio below.
const SMALL: usize = 1_024;

/// Large end. 16x `SMALL`, and chosen against the interpreter's step budget:
/// the budget is 4,000,000 steps and this schema spends roughly 40 per
/// element, so a linear match lands near 16% of it and
/// `Caveat::BudgetExhausted` first appears between N=65,536 and N=131,072.
/// That leaves this size comfortably decidable while keeping the budget a
/// meaningful ceiling — see `interp_stays_within_its_step_budget`.
const LARGE: usize = 16_384;

/// How much more a single element may cost at `LARGE` than at `SMALL`.
///
/// Linear is 1.0 and both engines measure 1.0 on this box; the widest margin
/// anything here actually uses is the 1.3 that three failing alternatives per
/// element cost over none. The bound is loose because the number only has to
/// separate linear from super-linear: the behaviour this guards against
/// overshoots by factors of thousands long before N reaches `SMALL`, so there
/// is no reason to buy sensitivity at the cost of flaking on a loaded machine.
const MAX_PER_ELEMENT_RATIO: f64 = 10.0;

// ─── Harness ─────────────────────────────────────────────────────────────────

fn document(src: &str) -> Cddl {
    build_cddl(lex(src).unwrap_or_else(|e| panic!("lex failed: {e}")))
        .unwrap_or_else(|e| panic!("parse failed: {e}"))
}

fn lowered(cddl: &Cddl) -> Schema {
    let result = ir::lower(cddl);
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
        "lowering left the IR invalid: {violations:#?}"
    );
    result.schema
}

// ─── Input construction ──────────────────────────────────────────────────────

fn head(mt: u8, n: usize) -> Vec<u8> {
    let mt = mt << 5;
    if n < 24 {
        vec![mt | n as u8]
    } else if n <= u8::MAX as usize {
        vec![mt | 24, n as u8]
    } else if n <= u16::MAX as usize {
        let mut v = vec![mt | 25];
        v.extend_from_slice(&(n as u16).to_be_bytes());
        v
    } else {
        let mut v = vec![mt | 26];
        v.extend_from_slice(&u32::try_from(n).expect("size fits u32").to_be_bytes());
        v
    }
}

fn text(s: &str) -> Vec<u8> {
    let mut v = head(3, s.len());
    v.extend_from_slice(s.as_bytes());
    v
}

/// One `{"id": "rN", "action": <action>}` map.
fn rule_entry(n: usize, action: &[u8]) -> Vec<u8> {
    let mut v = head(5, 2);
    v.extend(text("id"));
    v.extend(text(&format!("r{n}")));
    v.extend(text("action"));
    v.extend_from_slice(action);
    v
}

/// `["drop"]` — the *fourth* alternative of `FIXTURE`'s choice, deliberately:
/// three one-element array alternatives have to fail on every element before
/// the matching one is reached, which is the condition the report's cost grew
/// with.
fn drop_action() -> Vec<u8> {
    let mut v = head(4, 1);
    v.extend(text("drop"));
    v
}

/// `{"rules": [{"id": "r1", "action": ["drop"]}, ...]}` with `n` rules.
fn input(n: usize) -> Vec<u8> {
    let mut v = head(5, 1);
    v.extend(text("rules"));
    v.extend(head(4, n));
    let action = drop_action();
    for i in 1..=n {
        v.extend(rule_entry(i, &action));
    }
    v
}

/// The same, except the last element's action is an empty map rather than any
/// array, so no alternative of the choice can match it.
fn input_with_bad_tail(n: usize) -> Vec<u8> {
    assert!(n > 0, "need at least the one bad element");
    let mut v = head(5, 1);
    v.extend(text("rules"));
    v.extend(head(4, n));
    let action = drop_action();
    for i in 1..n {
        v.extend(rule_entry(i, &action));
    }
    v.extend(rule_entry(n, &head(5, 0)));
    v
}

// ─── Measurement ─────────────────────────────────────────────────────────────

/// Per-element wall-clock cost of `cbor_check` over `n` elements of `src`.
fn cbor_check_per_element(src: &str, n: usize) -> Duration {
    let cddl = document(src);
    let cbor = input(n);
    let start = Instant::now();
    let mismatches = check_cbor(&cbor, &cddl, Some("body"), &Config::all())
        .unwrap_or_else(|e| panic!("cbor_check refused the input: {e}"));
    let elapsed = start.elapsed();
    assert!(
        mismatches.is_empty(),
        "N={n}: valid input rejected: {mismatches:#?}"
    );
    elapsed / u32::try_from(n).expect("size fits u32")
}

/// Per-element wall-clock cost of `ir::interp` over `n` elements of `src`.
fn interp_per_element(src: &str, n: usize) -> Duration {
    let schema = lowered(&document(src));
    let rule = schema.lookup("body").expect("`body` must survive lowering");
    let cbor = input(n);
    let start = Instant::now();
    let outcome = interp::check_rule_with(&schema, rule, &cbor, MatchPolicy::RFC)
        .unwrap_or_else(|e| panic!("interp refused the input: {e}"));
    let elapsed = start.elapsed();
    assert!(outcome.matched, "N={n}: valid input rejected");
    assert!(
        outcome.is_exact(),
        "N={n}: the verdict is not a decision: {:?}",
        outcome.caveats
    );
    elapsed / u32::try_from(n).expect("size fits u32")
}

fn assert_linear(engine: &str, small: Duration, large: Duration) {
    let ratio = large.as_secs_f64() / small.as_secs_f64();
    assert!(
        ratio <= MAX_PER_ELEMENT_RATIO,
        "{engine}: per-element cost grew {ratio:.1}x from N={SMALL} ({small:?}) to \
         N={LARGE} ({large:?}), over the {MAX_PER_ELEMENT_RATIO:.0}x bound — \
         matching a choice of similar array shapes must stay linear in the \
         number of elements"
    );
}

// ─── Both engines are linear in the number of elements ───────────────────────

#[test]
fn cbor_check_is_linear_in_the_element_count() {
    assert_linear(
        "cbor_check",
        cbor_check_per_element(FIXTURE, SMALL),
        cbor_check_per_element(FIXTURE, LARGE),
    );
}

#[test]
fn interp_is_linear_in_the_element_count() {
    assert_linear(
        "ir::interp",
        interp_per_element(FIXTURE, SMALL),
        interp_per_element(FIXTURE, LARGE),
    );
}

/// The clock-free half of the guard, and the stronger one.
///
/// The interpreter charges one unit per step against a fixed budget and
/// reports `Caveat::BudgetExhausted` rather than guessing when it runs out.
/// So a decided verdict at `LARGE` *is* a proof that the match completed in
/// under 4,000,000 steps, with no reference to wall-clock time and nothing for
/// a loaded machine to perturb. Anything super-linear on this shape exhausts
/// the budget long before N reaches `LARGE`: at the growth rate the reported
/// gem exhibited, the equivalent ceiling would be passed by N=6.
#[test]
fn interp_stays_within_its_step_budget() {
    let schema = lowered(&document(FIXTURE));
    let rule = schema.lookup("body").expect("`body` must survive lowering");
    let outcome = interp::check_rule_with(&schema, rule, &input(LARGE), MatchPolicy::RFC)
        .expect("interp must accept the input");
    assert!(
        outcome.is_exact(),
        "N={LARGE} must be decided inside the step budget, not assumed: {:?}",
        outcome.caveats
    );
    assert!(outcome.matched, "N={LARGE} is valid against the schema");
}

// ─── Cost does not depend on the position of the matching alternative ────────

/// The mechanism behind the reported blow-up was that each alternative failing
/// before the matching one left a record whose construction cost grew with
/// what was already recorded. The observable consequence is that the position
/// of the matching alternative changes the cost — moving `["drop"]` to the
/// front of the gem's choice makes the same input flat.
///
/// Here it must not matter at all: three failed alternatives per element
/// (`FIXTURE`) and none (`MATCHING_FIRST`) have to cost the same to within the
/// same loose bound, and so does folding the choice away entirely (`FOLDED`,
/// the report's own workaround).
#[test]
fn cost_is_independent_of_how_many_alternatives_fail_first() {
    for (engine, measure) in [
        (
            "cbor_check",
            cbor_check_per_element as fn(&str, usize) -> Duration,
        ),
        (
            "ir::interp",
            interp_per_element as fn(&str, usize) -> Duration,
        ),
    ] {
        let matching_last = measure(FIXTURE, LARGE);
        for (shape, src) in [("matching-first", MATCHING_FIRST), ("folded", FOLDED)] {
            let baseline = measure(src, LARGE);
            let ratio = matching_last.as_secs_f64() / baseline.as_secs_f64();
            assert!(
                ratio <= MAX_PER_ELEMENT_RATIO,
                "{engine}: three failing alternatives per element cost {ratio:.1}x \
                 what {shape} does ({matching_last:?} vs {baseline:?}), over the \
                 {MAX_PER_ELEMENT_RATIO:.0}x bound — the position of the matching \
                 alternative must not drive the cost"
            );
        }
    }
}

// ─── Verdicts, so the guard cannot be satisfied by not matching ──────────────

/// A scaling guard passes trivially if the matcher stops doing the work, so
/// pin the verdicts the timed paths depend on. `input` is checked by the
/// measurement helpers on every call; this covers the reject direction, at a
/// size where the failing element is the last of many.
#[test]
fn a_bad_element_is_still_rejected_at_scale() {
    let cddl = document(FIXTURE);
    let cbor = input_with_bad_tail(SMALL);

    let mismatches = check_cbor(&cbor, &cddl, Some("body"), &Config::all())
        .expect("cbor_check must accept the input as well-formed CBOR");
    assert!(
        !mismatches.is_empty(),
        "cbor_check accepted a rule whose action matches no alternative"
    );

    let schema = lowered(&cddl);
    let rule = schema.lookup("body").expect("`body` must survive lowering");
    let outcome = interp::check_rule_with(&schema, rule, &cbor, MatchPolicy::RFC)
        .expect("interp must accept the input");
    assert!(
        outcome.is_exact(),
        "the rejection must be a decision: {:?}",
        outcome.caveats
    );
    assert!(
        !outcome.matched,
        "interp accepted a rule whose action matches no alternative"
    );
}
