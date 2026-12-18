/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The Phase 10.2 gate: `ir::interp` must agree with `cbor_check`.
//!
//! `CDDL_IR_DESIGN.md` §14 sets the condition as "zero verdict disagreements on
//! the corpus. Where they disagree, each one is adjudicated against RFC 8610
//! Appendix C and recorded." This file is both the check and the record: every
//! known disagreement appears in [`ADJUDICATED`] with the section it was
//! decided against, and any disagreement *not* on that list fails the build.
//!
//! The corpus is a cross product. Every schema is matched against every CBOR
//! input, not only against the inputs it was written for, so most comparisons
//! are of the "should obviously not match" kind — which is where two
//! independent matchers most often turn out to disagree, because agreeing that
//! something matches needs one reason while agreeing that it does not needs
//! all of them.
//!
//! # What the policies are for
//!
//! `ir::interp` can match under four readings of the places RFC 8610 is silent
//! (design questions S2 and S3). Those are not compared against `cbor_check`,
//! which implements one reading; they are compared against *each other*, and
//! `policy_disagreements_are_measured` prints the counts. Those counts are the
//! deliverable: the WG can decide what to require with the cost of each choice
//! in front of it.

use tps_cddl::ir::interp::{self, MapPolicy, MatchPolicy, OccurPolicy, Outcome};
use tps_cddl::{Cddl, Config, build_cddl, check_cbor, ir, lex};

mod corpus;

use corpus::{Case, INPUTS, SCHEMAS, hex};

// ─── Adjudicated disagreements ───────────────────────────────────────────────

/// Why the two matchers differ on a schema.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Kind {
    /// RFC 8610 settles the question and `cbor_check` has it wrong. These are
    /// bugs to be fixed in `cbor_check`, recorded here rather than fixed in
    /// this phase because `cbor_check` is the oracle the rest of the crate's
    /// tests are written against, and changing an oracle and the thing it
    /// measures in one step measures nothing.
    OracleDefect,
    /// RFC 8610 does not settle the question, and the two matchers have taken
    /// different readings. These are the measurements for the working group.
    OpenReading,
}

/// A schema on which the two matchers differ, with the adjudication.
///
/// The record is per schema rather than per `(schema, input)` pair: the
/// interesting content is *why* a construct differs, and the inputs that show
/// it are already in [`INPUTS`]. Each entry is checked both ways — a schema
/// that disagrees must be listed, and a listed schema must still disagree, so
/// a fix in `cbor_check` surfaces as a stale entry rather than being quietly
/// absorbed.
struct Deviation {
    schema: &'static str,
    kind: Kind,
    /// The adjudication: what RFC 8610 says, and which matcher follows it.
    reason: &'static str,
}

const DEVIATIONS: &[Deviation] = &[
    // §2.2.2.1's two numeric classes — "int-range = 0..10 ; only integers
    // match" and "float-range = 0.0..10.0 ; only floats match", with mixed
    // bounds listed as NOT DEFINED — were an oracle defect on all four range
    // schemas: `cbor_check` reduced both bounds and the data item to `f64`,
    // which is exactly the representation that erases the distinction, so it
    // put `1.0` in `0..10` and `1` in `0.0..2.0`. Fixed in `cbor_check` (D1),
    // so `a = 0..10`, `a = 0...10`, `a = -10..10` and `a = 0.0..2.0` all agree
    // and no entry is listed here.
    //
    // ── §2.2.2.2: `&` builds a choice from a group ────────────────────────────
    // The named form `&b` was an oracle defect: `cbor_check` had an empty arm
    // for it and so imposed no constraint at all, which is how `&b` came to
    // match a map, a tag and `null`. The inline `&(...)` form was always
    // implemented, so only the one schema was affected. Fixed in `cbor_check`
    // (D2) by resolving the name to its group and routing both forms through
    // one walk of the group's values, so `a = &b` agrees and no entry is
    // listed here.
    //
    // The other half of §2.2.2.2 — a group choice spliced into a container,
    // where the enclosing map or array offers every arm and `cbor_check` kept
    // the first and discarded the rest (`ast.rs`'s `g.choices.first()`, five
    // sites) — was an oracle defect on `SPLICED_GROUP_CHOICE_MAP` and
    // `SPLICED_GROUP_CHOICE_ARRAY`, and the only one in this list that failed
    // in the safe direction. Fixed in `cbor_check` (D10) by keeping the group
    // rather than flattening it, so both agree and no entry is listed here.
    // Found in `draft-ietf-rats-corim-12`, which writes the construct three
    // times.
    //
    // §3.7's `~` was an oracle defect in both of its two readings — the group
    // case was never spliced and the tag case was inverted — and is now fixed
    // in `cbor_check` itself, so the corpus's unwrap schemas agree and no
    // entry is listed here.
    //
    // §3.5.4's cut — the section's own `extensible-map-example`, where a value
    // mismatch under the cut key must fail rather than fall through to the
    // wildcard — was an oracle defect: `cbor_check` never read the cut flag at
    // all, and `MemberKey::Bareword`/`Value` carry no flag to read because the
    // `:` form is cut by construction. Fixed in `cbor_check` (D4), so the
    // schema agrees and no entry is listed here.
    //
    // Appendix C — "a map matches when its pairs *can be ordered* to match",
    // which also means every pair must be matched by some entry — was an
    // oracle defect on `{* tstr => int}` and `{* tstr => any}`, where a
    // group-wide `has_wildcard` flag forgave every unclaimed pair including
    // the ones the wildcard's own key type rejects. Fixed in `cbor_check`
    // (D5), so those two schemas now agree and no entry is listed here.
    //
    // ── §3.2: an occurrence repeats the group as a unit ───────────────────────
    // "A group entry with an occurrence indicator matches sequences of
    // name/value pairs that are composed by concatenating a number of sequences
    // that the basic group entry matches." The unit is the whole group, and
    // `cbor_check` flattened it: the indicator was spread over the members one
    // at a time, so `a = [* (int, int)]` accepted `[1]` and could not reach
    // `[1,2,3]` at all, and `a = [+ (int // tstr)]` matched at most one
    // repetition rather than letting each choose its arm (§2.2.2.2). The same
    // loss reached without any inline group and without any repetition above
    // one, on `OPTIONAL_GROUP_SPLICE_MAP` and `OPTIONAL_GROUP_SPLICE_ARRAY`:
    // `ast.rs`'s `promote_optional` made `? g`'s members optional separately,
    // so half a group matched — the commonest shape in published schemas.
    // Fixed in `cbor_check` (D6 and D12) by matching an occurrence over a group
    // rather than flattening it into its members, so all four schemas agree and
    // no entry is listed here.
    //
    // ── §3.9: the plugs on a group socket are a group choice ──────────────────
    // "The group socket is a group choice between all the groups that have been
    // added to it." `cbor_check` concatenated the plugs' entries into one
    // group, which is a different group, and the direction of the error
    // depended on the occurrence indicator on the splice: `TWO_PLUGS_MANDATORY`
    // rejected the one plug a choice permits, and `TWO_PLUGS_UNDER_STAR`
    // accepted a fragment of one. Both were listed here. The mandatory case
    // went when D11 was first narrowed; the repeating case needed the
    // group-wise occurrence above, because what `*` means is any number of
    // *complete* repetitions of the choice — so `{0:0, 1:1, 2:2, 3:"a", 4:"a"}`
    // is one of each plug and matches, `{0:0, 1:1, 4:"a"}` is one entry from
    // each and does not, and `{0:0, 1:1}` is half of plug 1 and does not. No
    // flat entry list could hold all three answers at once; the group-node tree
    // can, so no entry is listed here either.
    //
    // ── §3.8.1: `.size` on a uint is a value range ────────────────────────────
    // "uint .size 1" is given as "equivalent to 0...256": a bound on the value,
    // not on the number of bytes the encoder happened to use. `cbor_check`'s
    // size check covered text, byte, array and map lengths and never reached an
    // integer, so it accepted every uint — an oracle defect on `a = uint
    // .size 1` and `a = uint .size 2`. Fixed in `cbor_check` (D7), so both
    // agree and no entry is listed here. The same change dropped the array and
    // map arms, which §3.8.1 does not define and which this corpus could never
    // have caught: the controlled type gates them, so `bstr .size 2` rejects an
    // array in both matchers before the size is ever consulted, and reaching
    // them means writing a schema RFC 8610 does not define.
    // ── Recursion through a repeated entry ────────────────────────────────────
    // `a = [any, * a]` and the mutually recursive `a = [* b]` / `b = [* a]`
    // were here: `cbor_check` detected a cycle on the rule *name* alone and
    // treated it as matching `any`, so every element under a recursive
    // reference went unchecked. RFC 8610 §3.1 places no limit on recursion and
    // Appendix C requires every element to be matched. D8, fixed by keying the
    // in-progress set on `(name, data position)`, so that recursion which
    // descends into the data re-enters normally and only a self-reference at
    // the same position is a cycle.
    // ── Appendix C: occurrence as a group choice over repetition counts ───────
    // The one genuinely open case in this list. Appendix C expands an
    // occurrence into "a (possibly infinite) group choice that contains
    // choices with the group repeated each of the occurrences times" under PEG
    // first-match semantics, but does not say in which order those choices are
    // tried. `interp` under `MatchPolicy::RFC` accepts if any count works;
    // `cbor_check` takes the longest run and does not reconsider, which is
    // `OccurPolicy::Committed`. Design question S3.
    Deviation {
        schema: "a = [* int, int]",
        kind: Kind::OpenReading,
        reason: "Appendix C leaves the order of an occurrence's expansion \
                 unstated (S3): `interp` reconsiders the repetition count, \
                 `cbor_check` commits to the longest run",
    },
    // The same open question, reached from a deployed specification rather
    // than from a schema written to provoke it. RFC 9052 §4.4's optional
    // `sign_protected` sits in the *middle* of the array and its type
    // overlaps `external_aad`'s, so `["Signature1", h'', h'', h'']` matches
    // only if the optional element can be reconsidered after the elements
    // after it fail. `cbor_check` consumes it and then runs out of elements.
    Deviation {
        schema: corpus::SIG_STRUCTURE,
        kind: Kind::OpenReading,
        reason: "Appendix C leaves the order of an occurrence's expansion \
                 unstated (S3), here for an `?` in the middle of an array \
                 whose type overlaps the element after it: `interp` gives up \
                 the optional element, `cbor_check` keeps it and fails",
    },
    // ── Appendix D: the standard prelude ──────────────────────────────────────
    //
    // Nothing is listed here any more, and the group is kept as a marker.
    // Twenty schemas and twenty-four pairs stood here: `cbor_check` resolved
    // prelude names through a hand-written table instead of through the
    // prelude's own CDDL, wrongly in three independent directions (D9 in
    // `CBOR_CHECK_DEFECTS.md` has the account). The table's tag-based half is
    // gone and the names now resolve through `validator::PRELUDE`, which is
    // Appendix D verbatim and is the same text `ir::lower` lowers -- so the two
    // matchers agree on all twenty by construction rather than by coincidence.
    //
    // There was no `OpenReading` in this group and there could not have been.
    // Appendix D is a CDDL document, not prose: an engine that reads it has
    // nothing left to decide.
];

// ─── Harness ─────────────────────────────────────────────────────────────────

struct Prepared {
    cddl: Cddl,
    schema: ir::Schema,
    rule: ir::RuleId,
}

fn prepare(case: &Case) -> Prepared {
    let cddl = build_cddl(lex(case.src).unwrap_or_else(|e| panic!("{}: lex: {e}", case.src)))
        .unwrap_or_else(|e| panic!("{}: parse: {e}", case.src));
    let schema = ir::lower(&cddl).schema;
    let rule = schema
        .lookup(case.root)
        .unwrap_or_else(|| panic!("{}: no rule named `{}`", case.src, case.root));
    Prepared { cddl, schema, rule }
}

/// The oracle's verdict: `cbor_check` reports mismatches, and no mismatches is
/// a match.
fn oracle(cbor: &[u8], cddl: &Cddl, root: &str) -> Option<bool> {
    check_cbor(cbor, cddl, Some(root), &Config::all())
        .ok()
        .map(|m| m.is_empty())
}

fn ir_verdict(p: &Prepared, cbor: &[u8], policy: MatchPolicy) -> Outcome {
    interp::check_rule_with(&p.schema, p.rule, cbor, policy)
        .unwrap_or_else(|e| panic!("interp refused a corpus input: {e}"))
}

// ─── The gate ────────────────────────────────────────────────────────────────

#[test]
fn the_ir_matcher_agrees_with_cbor_check_on_the_whole_corpus() {
    let mut compared = 0usize;
    let mut skipped = 0usize;
    let mut unexpected: Vec<String> = Vec::new();
    let mut seen = vec![0usize; DEVIATIONS.len()];

    for case in SCHEMAS {
        let p = prepare(case);
        for (label, bytes) in INPUTS {
            let cbor = hex(bytes);
            let Some(expected) = oracle(&cbor, &p.cddl, case.root) else {
                // `cbor_check` declined the schema outright, so there is no
                // verdict to compare against.
                skipped += 1;
                continue;
            };
            let got = ir_verdict(&p, &cbor, MatchPolicy::RFC);
            if !got.is_exact() {
                // The IR matcher says it did not decide this one. Comparing an
                // upper bound against a verdict would manufacture agreement
                // where there is none, in whichever direction happened to
                // flatter the implementation.
                skipped += 1;
                continue;
            }
            compared += 1;
            if got.matched == expected {
                continue;
            }
            match DEVIATIONS.iter().position(|d| d.schema == case.src) {
                Some(i) => seen[i] += 1,
                None => unexpected.push(format!(
                    "  {} against {label}: cbor_check says {expected}, ir::interp says {}",
                    case.src, got.matched
                )),
            }
        }
    }

    assert!(
        unexpected.is_empty(),
        "{} unadjudicated verdict disagreement(s); each must be decided against \
         RFC 8610 and added to DEVIATIONS, or fixed:\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );

    // A stale entry is as much a defect as a missing one: it means the record
    // claims a disagreement that is no longer there, so the next reader cannot
    // trust the rest of the list.
    for (dev, &n) in DEVIATIONS.iter().zip(&seen) {
        assert!(
            n > 0,
            "DEVIATIONS lists `{}` ({}), but the two matchers now agree on every \
             corpus input — remove the entry",
            dev.schema,
            dev.reason
        );
    }

    assert!(
        compared > 4000,
        "the corpus should compare thousands of pairs, not {compared}"
    );

    eprintln!("\ncompared {compared} verdict pairs, skipped {skipped} as undecided");
    for kind in [Kind::OracleDefect, Kind::OpenReading] {
        let pairs: usize = DEVIATIONS
            .iter()
            .zip(&seen)
            .filter(|(d, _)| d.kind == kind)
            .map(|(_, &n)| n)
            .sum();
        let schemas = DEVIATIONS.iter().filter(|d| d.kind == kind).count();
        eprintln!("{kind:?}: {schemas} schemas, {pairs} disagreeing pairs");
        for dev in DEVIATIONS.iter().filter(|d| d.kind == kind) {
            eprintln!(
                "  {}\n      {}",
                dev.schema.replace('\n', " / "),
                dev.reason
            );
        }
    }
}

#[test]
fn an_undecided_verdict_is_always_labelled_as_one() {
    // The skip in the gate above is only sound if a caveat really is recorded
    // whenever the matcher cannot decide. These are the constructs it knows it
    // cannot enforce, so each must come back inexact rather than quietly
    // accepting.
    //
    // Each gets an input that *reaches* the undecidable part. A text string
    // against `#0.24` decides cleanly on the major type alone and would say
    // nothing about whether the additional information was checked.
    for (src, input) in [
        ("a = tstr .regexp \"[a-z]+\"", "6161"),
        ("a = tstr .abnf \"1*DIGIT\"", "6161"),
        ("a = bstr .abnfb \"1*OCTET\"", "420102"),
        ("a = tstr .feature \"experimental\"", "6161"),
        ("a = 1 .plus 2", "01"),
        ("a = \"x\" .cat \"y\"", "6178"),
        ("a = tstr .det \"x\"", "6178"),
        // A head number given by a type rather than a literal (RFC 9165 §3),
        // which is design question S5.
        ("a = #6.<t>(tstr)\nt = 1234", "c16161"),
        // The additional information of a major type below 7 is the width of
        // the argument's encoding, which the decoder normalizes away.
        ("a = #0.24", "18ff"),
    ] {
        let case = Case { root: "a", src };
        let p = prepare(&case);
        let outcome = ir_verdict(&p, &hex(input), MatchPolicy::RFC);
        assert!(
            !outcome.is_exact(),
            "`{src}` cannot be enforced, so its verdict against {input} must carry a \
             caveat; got {outcome:?}"
        );
    }
}

#[test]
fn a_decided_verdict_never_carries_a_caveat() {
    // The converse, and the reason the gate compares as many pairs as it does:
    // ordinary CDDL must decide cleanly, or the skip above would quietly erode
    // the corpus.
    for case in SCHEMAS {
        let p = prepare(case);
        for (label, bytes) in INPUTS {
            let outcome = ir_verdict(&p, &hex(bytes), MatchPolicy::RFC);
            // `#M.ai` for majors 0..=5 and non-literal head numbers are the
            // two constructs in the schema corpus that are legitimately
            // undecidable; nothing else should be.
            let excusable = case.src.contains("#6.<") || outcome.caveats.is_empty();
            assert!(
                excusable,
                "`{}` against {label} should decide cleanly, but reported {:?}",
                case.src, outcome.caveats
            );
        }
    }
}

// ─── The measurements for S2 and S3 ──────────────────────────────────────────

#[test]
fn policy_disagreements_are_measured() {
    // The deliverable of this phase. Each counter is the number of
    // (schema, input) pairs on which one reading of RFC 8610 accepts and
    // another rejects — which is the number the WG needs in order to weigh
    // "what the text says" against "what a decoder can implement".
    let mut total = 0usize;
    let mut map_only = Vec::new();
    let mut occur_only = Vec::new();
    let mut both = Vec::new();

    for case in SCHEMAS {
        let p = prepare(case);
        for (label, bytes) in INPUTS {
            let cbor = hex(bytes);
            let rfc = ir_verdict(&p, &cbor, MatchPolicy::RFC);
            if !rfc.is_exact() {
                continue;
            }
            total += 1;

            let greedy = ir_verdict(
                &p,
                &cbor,
                MatchPolicy {
                    map: MapPolicy::Greedy,
                    occur: OccurPolicy::Backtrack,
                },
            );
            let committed = ir_verdict(
                &p,
                &cbor,
                MatchPolicy {
                    map: MapPolicy::Search,
                    occur: OccurPolicy::Committed,
                },
            );
            let one_pass = ir_verdict(&p, &cbor, MatchPolicy::ONE_PASS);

            let note = format!("{} against {label}", case.src);
            if greedy.matched != rfc.matched {
                map_only.push(note.clone());
            }
            if committed.matched != rfc.matched {
                occur_only.push(note.clone());
            }
            if one_pass.matched != rfc.matched {
                both.push(note);
            }

            // Every narrower reading must be *narrower*: it may reject what
            // the RFC reading accepts and never the reverse. A violation here
            // would mean one of the engines is not implementing a restriction
            // of the other, which would invalidate the measurement rather than
            // merely perturb it.
            for (name, narrow) in [
                ("greedy maps", &greedy),
                ("committed occurrences", &committed),
                ("one pass", &one_pass),
            ] {
                assert!(
                    !narrow.matched || rfc.matched,
                    "{name} accepted `{}` against {label} where the RFC reading rejected it; \
                     a narrower policy must not widen the language",
                    case.src
                );
            }
        }
    }

    eprintln!("\nPolicy disagreement over {total} decided (schema, input) pairs:");
    eprintln!(
        "  S2  greedy maps alone:            {:>4} ({:.2}%)",
        map_only.len(),
        100.0 * map_only.len() as f64 / total as f64
    );
    eprintln!(
        "  S3  committed occurrences alone:  {:>4} ({:.2}%)",
        occur_only.len(),
        100.0 * occur_only.len() as f64 / total as f64
    );
    eprintln!(
        "  both (the one-pass reading):      {:>4} ({:.2}%)",
        both.len(),
        100.0 * both.len() as f64 / total as f64
    );
    for (title, cases) in [
        (
            "S2 — maps the RFC reading accepts and a one-pass decoder cannot",
            &map_only,
        ),
        (
            "S3 — occurrences the RFC reading accepts and commitment cannot",
            &occur_only,
        ),
    ] {
        eprintln!("\n{title}:");
        for c in cases {
            eprintln!("  {c}");
        }
    }

    // Both questions must actually be live on this corpus, or the numbers
    // above are measuring nothing and the corpus needs the construct added
    // rather than the assertion relaxed.
    assert!(
        !map_only.is_empty(),
        "no input distinguishes map search from map greed, so S2 is unmeasured"
    );
    assert!(
        !occur_only.is_empty(),
        "no input distinguishes occurrence backtracking from commitment, so S3 is unmeasured"
    );
}

// ─── Properties that hold under every policy ─────────────────────────────────

#[test]
fn the_normative_cases_from_the_rfcs_match_as_written() {
    // Cases whose verdict RFC 8610 states in prose, so they pin the
    // interpretation rather than the implementation. Each is checked under
    // every policy, because none of them is in the region the policies differ
    // over.
    let cases: &[(&str, &str, &str, bool)] = &[
        // §3.5.4's own example: the cut makes a non-int value under the
        // optional key a mismatch rather than falling through to the wildcard.
        (
            "cut rejects the fall-through",
            "a = {? \"optional-key\" ^ => int, * tstr => any}",
            "a16c6f7074696f6e616c2d6b65796d6e6f6e2d696e742d76616c7565",
            false,
        ),
        (
            "cut still admits the right type",
            "a = {? \"optional-key\" ^ => int, * tstr => any}",
            "a16c6f7074696f6e616c2d6b657901",
            true,
        ),
        (
            "without the cut the wildcard catches it",
            "a = {? \"optional-key\" => int, * tstr => any}",
            "a16c6f7074696f6e616c2d6b65796d6e6f6e2d696e742d76616c7565",
            true,
        ),
        // §3.8.6: ".default" implies ".ne", so the default value is the one
        // thing the member may not carry.
        (
            "a default value may not be sent",
            "a = {? b: int .default 0}",
            "a1616200",
            false,
        ),
        (
            "a non-default value may",
            "a = {? b: int .default 0}",
            "a1616201",
            true,
        ),
        (
            "and the member may be absent",
            "a = {? b: int .default 0}",
            "a0",
            true,
        ),
        // §3.8.6 compares numbers within a class: an integer literal does not
        // match a float-encoded one.
        ("1 is not 1.0", "a = 1", "f93c00", false),
        ("1.0 is not 1", "a = 1.0", "01", false),
        (
            "1.0 is 1.0 at any width",
            "a = 1.0",
            "fb3ff0000000000000",
            true,
        ),
        // §3.2: an occurrence indicator applies to the group as a unit, so a
        // repeated pair cannot be split across repetitions.
        (
            "pairs repeat as pairs",
            "a = [* (int, tstr)]",
            "8401616102 6162",
            true,
        ),
        (
            "an odd tail does not",
            "a = [* (int, tstr)]",
            "83016161 02",
            false,
        ),
        // Appendix C: an array element is complemented by a wildcard key, so a
        // member key in an array position constrains nothing.
        (
            "array member keys are wildcards",
            "a = [x: int, y: int]",
            "820102",
            true,
        ),
        // Appendix C: an entry with no member key cannot match a map.
        (
            "a keyless entry cannot match a map",
            "a = {int}\nz = 1",
            "a10101",
            false,
        ),
        // §3.9: an unplugged socket matches nothing, which narrows rather than
        // widens.
        (
            "an unplugged type socket matches nothing",
            "a = $nope",
            "01",
            false,
        ),
        (
            "an unplugged group socket leaves an empty group",
            "a = {$$nope}",
            "a0",
            true,
        ),
    ];

    for &(label, src, bytes, expected) in cases {
        let case = Case { root: "a", src };
        let p = prepare(&case);
        let cbor = hex(&bytes.replace(' ', ""));
        for policy in MatchPolicy::ALL {
            let got = ir_verdict(&p, &cbor, policy);
            assert_eq!(
                got.matched, expected,
                "{label}: `{src}` under {policy:?} gave {} for {bytes}",
                got.matched
            );
        }
    }
}

#[test]
fn the_s2_cut_readings_this_crate_implements_are_pinned() {
    // `CDDL_IR_DESIGN.md` §12 S2 names the reading of RFC 8610 §3.5.4 this
    // crate implements and prints a table of verdicts. Pin both, or the next
    // change to the automaton falsifies the document silently.
    let settled: &[(&str, &str, &str, bool)] = &[
        // A cut does not cross a `//` boundary. This is the reduced form of
        // RFC 9880 Appendix A's `jso-items`: arm 1's bareword key carries an
        // implied cut and its value type rejects "object", so the later arms
        // must still be tried. Appendix A's parenthetical says a cut disables
        // alternatives in containing choices, which would make three of four
        // arms of a Standards Track schema unreachable.
        (
            "cut stops at a // boundary",
            "a = {(type: \"number\") // (\"type\" => \"object\") // (type: tstr)}",
            "a1 6474797065 66 6f626a656374",
            true,
        ),
        (
            "and still does when the choice is optional",
            "a = {? ((type: \"number\") // (\"type\" => \"object\"))}",
            "a1 6474797065 66 6f626a656374",
            true,
        ),
        // The scope is a chain of choice alternatives rather than a syntactic
        // test, so splicing a named group in as an arm does not change it.
        (
            "cut scope survives a named-group splice",
            "a = {g // (\"type\" => \"object\")}\ng = (type: \"number\")",
            "a1 6474797065 66 6f626a656374",
            true,
        ),
        // Reading (B) of §12 S2: a cut speaks for the pair its entry would have
        // claimed, not for every key in the entry's key type. Under the
        // key-type reading (A) the wildcard could not take "b" and this fails.
        (
            "a cut claims a pair, not a key type",
            "a = {? tstr ^ => int, * tstr => any}",
            "a2 6161 01 6162 6178",
            true,
        ),
        // A cut is nevertheless transparent to an occurrence indicator, even
        // though Appendix C calls an occurrence a group choice. Without that,
        // the zero-repetition alternative lets the wildcard absorb the pair and
        // §3.5.4's own motivating example stops working.
        (
            "cut is transparent to an occurrence",
            "a = {* (k: int), * tstr => any}",
            "a1 616b 6178",
            false,
        ),
    ];

    for &(label, src, bytes, expected) in settled {
        let p = prepare(&Case { root: "a", src });
        let cbor = hex(&bytes.replace(' ', ""));
        for policy in MatchPolicy::ALL {
            assert_eq!(
                ir_verdict(&p, &cbor, policy).matched,
                expected,
                "{label}: `{src}` under {policy:?} disagrees with §12 S2"
            );
        }
    }

    // What that reading costs, and the one §12 S2 case whose verdict is
    // policy-dependent. A cut on a non-singleton key type makes the map
    // sensitive to the order the encoder wrote its pairs in, which Appendix C's
    // "can be ordered in such a way" is meant to rule out. Only full
    // backtracking recovers order-independence, and a one-pass decoder cannot
    // implement that. Expectations are in `MatchPolicy::ALL` order.
    let src = "a = {? tstr ^ => int, * tstr => any}";
    let p = prepare(&Case { root: "a", src });
    for (label, bytes, expected) in [
        (
            "a before b",
            "a2 6161 01 6162 6178",
            [true, true, true, true],
        ),
        (
            "b before a",
            "a2 6162 6178 6161 01",
            [true, false, false, false],
        ),
    ] {
        let cbor = hex(&bytes.replace(' ', ""));
        for (policy, want) in MatchPolicy::ALL.iter().zip(expected) {
            assert_eq!(
                ir_verdict(&p, &cbor, *policy).matched,
                want,
                "{label} under {policy:?}: §12 S2's order-dependence table is stale"
            );
        }
    }
}

#[test]
fn malformed_cbor_is_refused_rather_than_mismatched() {
    // A decode failure is not a mismatch: the caller needs to tell "this is
    // not CBOR" from "this is CBOR that your schema does not describe", and
    // collapsing the two is how a validator ends up blaming a schema for an
    // encoder's bug.
    let p = prepare(&Case {
        root: "a",
        src: "a = any",
    });
    for (label, bytes) in [
        ("truncated array", "82 01"),
        ("truncated head", "18"),
        ("trailing bytes", "01 01"),
        ("indefinite length", "9f 01 ff"),
        ("empty input", ""),
    ] {
        let cbor = hex(&bytes.replace(' ', ""));
        assert!(
            interp::check_rule(&p.schema, p.rule, &cbor).is_err(),
            "{label} must be refused, not reported as a mismatch"
        );
    }
}

#[test]
fn a_schema_with_no_entry_point_is_refused() {
    // RFC 9682 §3.1 permits a document with no rules, and lowering produces a
    // schema with no root for one. Matching has to say so rather than invent
    // an answer.
    let cddl = build_cddl(lex("").unwrap()).unwrap();
    let schema = ir::lower(&cddl).schema;
    assert_eq!(
        interp::check(&schema, &[0x01]),
        Err(interp::InterpError::NoRoot)
    );
}

#[test]
fn a_generic_template_is_refused_as_an_entry_point() {
    // A template describes a family of types, not a type, so there is nothing
    // for a data item to match. Lowering already declines to nominate one as
    // the root; asking for one by name has to fail the same way.
    let cddl = build_cddl(lex("p<t> = [t]\nb = p<int>").unwrap()).unwrap();
    let schema = ir::lower(&cddl).schema;
    let template = schema.lookup("p").expect("the template is a rule");
    assert_eq!(
        interp::check_rule(&schema, template, &[0x81, 0x01]),
        Err(interp::InterpError::Template(template))
    );
}

#[test]
fn matching_terminates_on_a_pathological_schema() {
    // A reference matcher that searches has to be bounded, or a schema becomes
    // a denial of service against the tool that reads it. Each of these is a
    // shape that makes the search expensive rather than deep, which is why the
    // bound is a work budget and not a recursion limit.
    for (label, src, bytes) in [
        // Three interchangeable wildcard entries over eight pairs: every pair
        // fits every entry, so the ordering search has 8! paths open to it and
        // has to bound itself rather than enumerate them.
        (
            "wide wildcard map",
            "a = {* any => any, * any => any, * any => any}",
            "a8616101616202616303616404616505616606616707616808",
        ),
        // Nested unbounded repetition of a group that can match nothing.
        ("nullable repetition", "a = [* (? int)]", "83010203"),
        // A lower bound far beyond anything the input can supply.
        ("huge lower bound", "a = [100000000* int]", "83010203"),
        // Self-reference through an unbounded occurrence, against nesting
        // deep enough that each level recompiles an automaton.
        ("recursive array", "a = [* a]", "8181818180"),
    ] {
        let case = Case { root: "a", src };
        let p = prepare(&case);
        let cbor = hex(bytes);
        for policy in MatchPolicy::ALL {
            // The requirement is termination with an honest answer, not a
            // particular verdict: a budget-exhausted outcome is a legitimate
            // result here and says so in its caveats.
            let outcome = ir_verdict(&p, &cbor, policy);
            let _ = outcome.matched;
            assert!(
                outcome.is_exact()
                    || outcome.caveats.iter().any(|c| matches!(
                        c,
                        interp::Caveat::BudgetExhausted | interp::Caveat::OccurrenceBeyondInput
                    )),
                "{label} under {policy:?} must either decide or say why it could not; got {:?}",
                outcome.caveats
            );
        }
    }
}

#[test]
fn every_shipped_cddl_file_can_be_matched_against() {
    // The lowering gate proves the file corpus lowers. This proves the result
    // is something the matcher can actually run on, which is a stronger claim:
    // a schema full of unreachable scaffolding would satisfy the first and
    // fail here.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut checked = 0usize;
    let mut files = Vec::new();
    collect_cddl(&dir, &mut files);
    files.sort();

    for path in &files {
        let src = std::fs::read_to_string(path).expect("fixture is readable");
        let Ok(cddl) = lex(&src).and_then(build_cddl) else {
            continue;
        };
        let schema = ir::lower(&cddl).schema;
        let Some(root) = schema.root() else { continue };
        for (_, bytes) in INPUTS {
            let outcome = interp::check_rule(&schema, root, &hex(bytes));
            // The verdict is immaterial; what matters is that no input drives
            // the matcher into a panic or an error on a schema that lowered.
            assert!(
                outcome.is_ok(),
                "{}: matching refused a well-formed input: {:?}",
                path.display(),
                outcome.err()
            );
            // Scaffolding reaching the matcher means a lowering pass left
            // something behind that `validate` did not catch.
            let caveats = outcome.expect("checked above").caveats;
            assert!(
                !caveats
                    .iter()
                    .any(|c| matches!(c, interp::Caveat::Scaffolding(_))),
                "{}: lowering left scaffolding reachable: {caveats:?}",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(
        checked > 15,
        "the file corpus should not have shrunk to {checked} matchable schemas"
    );
}

fn collect_cddl(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_cddl(&path, out);
        } else if path.extension().is_some_and(|e| e == "cddl") {
            out.push(path);
        }
    }
}
