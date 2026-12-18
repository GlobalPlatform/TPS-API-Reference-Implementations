/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cddl_check`: validate CBOR against a CDDL schema and say *where* it failed.
//!
//! The headline tool, and the one with no CLI route before this work: `cddl check-cbor` prints
//! `mismatch at Report: expected map matching schema, got map of 3 keys` and nothing else -- no
//! path, no offset, no failing rule. A byte offset is precisely what a caller cannot compute for
//! itself, and `tps_cbor_core::cddl::trace` has had it all along.
//!
//! # Why the mismatch alone is not the answer
//!
//! `tps_cddl` reports a mismatch only at the rule the check *started from*, so a failure three
//! levels down comes back as one mismatch whose span is the whole document. [`Trace::pinpoints`]
//! is what names the offending value: the deep ends of unbroken chains of failing events. Both are
//! reported, because they say different things -- the mismatch says what the schema wanted, the
//! pinpoint says which value broke it -- and neither is derivable from the other.
//!
//! # Why `semantics` has three settings
//!
//! The full block is 3,707 of the 4,233 bytes `cddl check-cbor --json` emits: 88% of the response,
//! and *static*. Sending it with every check would make the dominant cost of the tool a constant.
//! `brief` keeps the part that changes a reader's conclusion -- which divergences could make a
//! pass wrong, and how many there are -- and points at `full` for the rest. The counts are
//! computed from [`SEMANTICS`] rather than written down here, because a divergence added to
//! `tps_cddl` must not leave a stale number in a reply. The table is empty at the time of
//! writing, so what `brief` carries is the policy and the open questions behind it; a reply still
//! states that in words rather than printing a row of zeroes.

use std::fmt::Write as _;
use std::ops::Range;

use tps_cbor_core::cddl::{self, Trace, TraceEvent};
use tps_cddl::ast::offset_to_line_col;
use tps_cddl::{Direction, SEMANTICS};

use crate::config::Config;
use crate::reply::{ToolOutcome, failed};
use crate::source;
use crate::tools::{CBOR_SOURCES, SCHEMA_SOURCES, optional_str, resolve};

/// How many mismatches and pinpoints to report before summarising the rest.
///
/// A schema with a top-level group choice can produce a long list of failures that are all the
/// same shape. Ten of each is enough to see the pattern; the count of what was left out is what
/// tells the caller there is a pattern to see.
const MAX_ROWS: usize = 10;

/// Lines of diagnostic notation either side of the first failure.
const EXCERPT_CONTEXT: usize = 2;

/// Answer a `cddl_check` call.
pub fn run(config: &Config, params: &serde_json::Value) -> ToolOutcome {
    let schema = source::text(config, resolve(params, "schema", &SCHEMA_SOURCES)?)?;
    let bytes = source::cbor(config, resolve(params, "cbor", &CBOR_SOURCES)?)?;
    let root = optional_str(params, "root")?;
    let detail = Detail::requested(params)?;

    // `Config::all()` because a schema using RFC 9165 or RFC 9682 constructions should be checked,
    // not refused. Note that the CBOR matcher ignores this argument entirely --
    // `tps_cddl/src/cbor_check.rs` names the parameter `_config` -- so today it affects only the
    // parse. That is a reported defect, not something this tool works around.
    let config_cddl = tps_cddl::Config::all();

    let parsed = match cddl::parse(&schema) {
        Ok(parsed) => parsed,
        Err(error) => {
            let diagnostic = cddl::diagnostic_for(&error);
            let (line, column) = offset_to_line_col(&schema, diagnostic.span.start);
            return failed(format!(
                "the schema does not parse at line {line}, column {column}: {}",
                diagnostic.message
            ));
        }
    };

    let start = cddl::start_rule(&parsed, None, root);
    let trace = match cddl::trace::check(&bytes, &parsed, start.name, &config_cddl) {
        Ok(trace) => trace,
        // The checker refused to run: malformed CBOR, or a schema with no rules at all. Not the
        // same thing as a document that does not match, and reported differently on purpose.
        Err(error) => return failed(format!("the check could not run: {error}")),
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "valid: {}",
        if trace.is_valid() { "yes" } else { "no" }
    );
    out.push_str(&start_line(&start, &schema));
    out.push_str(&failures(&trace, &schema));
    out.push_str(&detail.render());
    Ok(out)
}

/// How much of the matcher's reading to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// Engine, policy, counted divergences, and the IDs that matter.
    Brief,
    /// Everything in [`SEMANTICS`], including the three readings and the open questions.
    Full,
    /// Nothing. For a caller that has already read it this session.
    None,
}

impl Detail {
    fn requested(params: &serde_json::Value) -> Result<Self, crate::rpc::RpcError> {
        match optional_str(params, "semantics")? {
            None | Some("brief") => Ok(Self::Brief),
            Some("full") => Ok(Self::Full),
            Some("none") => Ok(Self::None),
            Some(other) => Err(crate::rpc::RpcError::invalid_params(format!(
                "`semantics` must be \"brief\", \"full\" or \"none\", not {other:?}"
            ))),
        }
    }

    fn render(self) -> String {
        match self {
            Self::None => String::new(),
            Self::Brief => brief_semantics(),
            Self::Full => full_semantics(),
        }
    }
}

/// Which rule the check started from, and anything surprising about how that was decided.
fn start_line(start: &cddl::validate::StartRule<'_>, schema: &str) -> String {
    let mut out = match start.name {
        Some(name) => {
            let (line, _) = rule_line(schema, name);
            format!("start rule: {name}{line}")
        }
        None => "start rule: none; the schema defines no rules".to_owned(),
    };
    if start.defaulted {
        out.push_str(" (the schema's first rule; no root was given)");
    }
    if let Some(rejected) = &start.rejected {
        let _ = write!(
            out,
            "\nthe requested root `{rejected}` names no rule in this schema; `;# include` merges \
             rules without a module qualifier, so a dotted name only exists under `;# import … as`"
        );
    }
    out.push('\n');
    out
}

/// `" at line N"` for a rule name found in the source, or nothing.
///
/// A textual search rather than a span from the AST, because `Rule` carries the name and the body
/// span and this is a convenience for a human reading the reply, not a coordinate anything acts on.
fn rule_line(schema: &str, name: &str) -> (String, usize) {
    for (index, line) in schema.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(name)
            && trimmed[name.len()..]
                .trim_start()
                .starts_with(['=', '/', '*'])
        {
            return (format!(" at line {}", index + 1), index + 1);
        }
    }
    (String::new(), 0)
}

/// Every reason the document was rejected, with coordinates in all three views.
fn failures(trace: &Trace, schema: &str) -> String {
    if trace.is_valid() {
        return String::new();
    }

    let mut out = String::new();
    let shown = trace.mismatches.len().min(MAX_ROWS);
    for mismatch in &trace.mismatches[..shown] {
        let _ = writeln!(
            out,
            "mismatch at {}: expected {}, got {}",
            mismatch.path, mismatch.expected, mismatch.got
        );
        let cbor = trace.span_for_path(&mismatch.path);
        let edn = trace.edn_for_path(&mismatch.path);
        out.push_str(&coordinates(
            trace,
            cbor.as_ref(),
            edn.as_ref(),
            None,
            schema,
        ));
    }
    if trace.mismatches.len() > shown {
        let _ = writeln!(
            out,
            "... {} further mismatches at the start rule",
            trace.mismatches.len() - shown
        );
    }

    let pinpoints = trace.pinpoints();
    if !pinpoints.is_empty() {
        let _ = writeln!(
            out,
            "\nthe innermost values that explain it ({} of them; a mismatch is reported only at \
             the start rule, so this is where to look):",
            pinpoints.len()
        );
        for event in pinpoints.iter().take(MAX_ROWS) {
            let _ = writeln!(out, "{} in rule {}", event.path, event.rule);
            out.push_str(&coordinates(
                trace,
                event.cbor.as_ref(),
                event.edn.as_ref(),
                event.cddl.as_ref(),
                schema,
            ));
        }
        if pinpoints.len() > MAX_ROWS {
            let _ = writeln!(out, "... {} more", pinpoints.len() - MAX_ROWS);
        }
        out.push_str(&excerpt(trace, pinpoints.first().copied()));
    }

    out.push_str(
        "\nexpected/got is reported only at the start rule: tps_cddl records no per-level \
         expectation, so the pinpoints say where, not what was wanted there.\n",
    );
    out
}

/// One indented line of coordinates for a failure.
fn coordinates(
    trace: &Trace,
    cbor: Option<&Range<usize>>,
    edn: Option<&Range<usize>>,
    cddl: Option<&Range<usize>>,
    schema: &str,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(range) = cbor {
        parts.push(format!("cbor {}..{}", range.start, range.end));
    }
    if let Some(range) = edn {
        let line = trace
            .edn
            .as_deref()
            .map(|edn| offset_to_line_col(edn, range.start).0);
        match line {
            Some(line) => parts.push(format!("edn {}..{} (line {line})", range.start, range.end)),
            None => parts.push(format!("edn {}..{}", range.start, range.end)),
        }
    }
    if let Some(range) = cddl {
        let (line, column) = offset_to_line_col(schema, range.start);
        parts.push(format!("cddl line {line}, column {column}"));
    }
    if parts.is_empty() {
        // Worth saying rather than leaving the row bare: a failure with no span is one the checker
        // reported before it reached any CBOR, and a caller looking for an offset should know that
        // none exists rather than assume the tool dropped it.
        return "  no span recorded for this failure\n".to_owned();
    }
    format!("  {}\n", parts.join(", "))
}

/// A few lines of diagnostic notation around the first failure, with the failing line marked.
fn excerpt(trace: &Trace, first: Option<&TraceEvent>) -> String {
    let Some(edn) = trace.edn.as_deref() else {
        return String::new();
    };
    let Some(range) = first.and_then(|event| event.edn.clone()) else {
        return String::new();
    };

    let (target, _) = offset_to_line_col(edn, range.start);
    let lines: Vec<&str> = edn.lines().collect();
    let from = target.saturating_sub(EXCERPT_CONTEXT).max(1);
    let to = (target + EXCERPT_CONTEXT).min(lines.len());

    let mut out = String::from("\ndiagnostic notation around it:\n");
    for number in from..=to {
        let marker = if number == target { '>' } else { ' ' };
        let _ = writeln!(out, "{marker} {number:>4} | {}", lines[number - 1]);
    }
    out
}

/// The part of [`SEMANTICS`] a caller needs on every check.
///
/// Every number here is counted from the table, never written down: a divergence added to
/// `tps_cddl` would otherwise leave a stale count in a reply that reads as authoritative.
fn brief_semantics() -> String {
    let total = SEMANTICS.divergences.len();
    let mut accepts = 0usize;
    let mut rejects = 0usize;
    let mut both = 0usize;
    for divergence in SEMANTICS.divergences {
        match divergence.direction {
            Direction::AcceptsTooMuch => accepts += 1,
            Direction::RejectsTooMuch => rejects += 1,
            Direction::Both => both += 1,
        }
    }
    let silent: Vec<&str> = SEMANTICS.silent_divergences().map(|d| d.id).collect();
    let questions: Vec<&str> = SEMANTICS.open_questions.iter().map(|q| q.id).collect();

    let mut out = format!("\nsemantics: {}, {}\n", SEMANTICS.engine, SEMANTICS.policy);
    if total == 0 {
        out.push_str("no known divergences from RFC 8610\n");
    } else {
        let _ = writeln!(
            out,
            "{total} known divergences from RFC 8610: {accepts} accept too much, {rejects} reject \
             too much, {both} both"
        );
        let _ = writeln!(
            out,
            "{} of {total} can accept data the schema rejects: {}",
            silent.len(),
            silent.join(", ")
        );
    }
    if !questions.is_empty() {
        let _ = writeln!(
            out,
            "open specification questions behind this reading: {}",
            questions.join(", ")
        );
    }
    out.push_str(if total == 0 {
        "a pass is only as strong as this engine's reading of the questions above. For the \
         readings, effects and references in full, call again with semantics: \"full\" -- it is \
         static, so once per investigation.\n"
    } else {
        "a pass is only as strong as those divergences not applying to your schema. For the \
         readings, effects and references in full, call again with semantics: \"full\" -- it is \
         static, so once per investigation.\n"
    });
    out
}

/// All of [`SEMANTICS`], for a caller that has decided it needs it.
fn full_semantics() -> String {
    let mut out = format!("\nsemantics: {}, {}\n", SEMANTICS.engine, SEMANTICS.policy);
    let _ = writeln!(out, "group choice: {}", SEMANTICS.group_choice);
    let _ = writeln!(out, "map entries: {}", SEMANTICS.map_entries);
    let _ = writeln!(out, "occurrences: {}", SEMANTICS.occurrences);

    let _ = writeln!(
        out,
        "\ndivergences from RFC 8610 ({}):",
        SEMANTICS.divergences.len()
    );
    for divergence in SEMANTICS.divergences {
        let _ = writeln!(
            out,
            "{} ({}) on {}: {} [{}]",
            divergence.id,
            divergence.direction.as_str(),
            divergence.construct,
            divergence.effect,
            divergence.reference
        );
    }

    let _ = writeln!(
        out,
        "\nopen specification questions ({}):",
        SEMANTICS.open_questions.len()
    );
    for question in SEMANTICS.open_questions {
        let _ = writeln!(
            out,
            "{}: {} -- this engine: {}",
            question.id, question.question, question.this_engine
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::UserKeyPolicy;
    use crate::reply::{SOFT_REPLY_BYTES, ToolError};

    fn config() -> Config {
        Config::resolve(
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-check/agent")),
            UserKeyPolicy::Hidden,
            Some(std::path::PathBuf::from("/tmp/cbor-mcp-check/out")),
        )
        .expect("explicit directories always resolve")
    }

    fn example(name: &str) -> String {
        format!("{}/../examples/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn demo(cbor: &str) -> serde_json::Value {
        json!({
            "schema_path": example("trace_demo.cddl"),
            "cbor_path": example(cbor),
        })
    }

    #[test]
    fn a_document_that_matches_says_so_and_names_the_rule_it_matched() {
        let out = run(&config(), &demo("trace_demo_good.cbor")).expect("checkable");
        assert!(out.starts_with("valid: yes"), "{out}");
        assert!(out.contains("start rule: Report"), "{out}");
        assert!(!out.contains("mismatch"), "{out}");
    }

    /// The thing the CLI cannot do today: a byte offset for the value that broke it.
    ///
    /// The CDDL coordinate is deliberately *not* asserted. `TraceEvent::cddl` is `None` for this
    /// trace -- `tps_cddl` records a schema span for some events and not others, and this pinpoint
    /// is one of the others -- so demanding one here would be a test for a thing the engine does not
    /// promise. What is asserted is that the row is a real coordinate row and not
    /// [`coordinates`]'s no-span fallback.
    #[test]
    fn a_failure_reports_the_offending_value_with_offsets_in_every_view() {
        let out = run(&config(), &demo("trace_demo_bad.cbor")).expect("checkable");
        assert!(out.starts_with("valid: no"), "{out}");
        assert!(out.contains("mismatch at Report"), "{out}");
        assert!(
            out.contains("the innermost values that explain it"),
            "a mismatch at the start rule is not an answer on its own: {out}"
        );
        assert!(out.contains("cbor "), "no CBOR offset: {out}");
        assert!(out.contains("edn "), "no EDN offset: {out}");
        assert!(!out.contains("no span recorded"), "{out}");
        assert!(out.contains("diagnostic notation around it"), "{out}");
        assert!(
            out.contains("expected/got is reported only at the start rule"),
            "the honest limit must be stated: {out}"
        );
    }

    #[test]
    fn a_requested_root_that_does_not_exist_is_reported_rather_than_silently_replaced() {
        let mut params = demo("trace_demo_good.cbor");
        params["root"] = json!("NoSuchRule");
        let out = run(&config(), &params).expect("checkable");
        assert!(out.contains("`NoSuchRule` names no rule"), "{out}");
    }

    #[test]
    fn a_schema_that_does_not_parse_fails_with_a_line_and_column() {
        let params = json!({ "schema_text": "a = = int", "cbor_hex": "01" });
        let error = run(&config(), &params).expect_err("unparseable");
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("does not parse at line 1"), "{message}");
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// Malformed CBOR is a different answer from CBOR that does not match, and must not be
    /// reported as a schema failure.
    #[test]
    fn cbor_that_does_not_decode_is_told_apart_from_cbor_that_does_not_match() {
        let params = json!({ "schema_text": "a = int", "cbor_hex": "ff" });
        let error = run(&config(), &params).expect_err("undecodable");
        assert!(matches!(error, ToolError::Failed(_)));
    }

    /// The brief block must be a fraction of the full one, which is the whole reason it exists:
    /// the full block is 88% of `cddl check-cbor --json`'s output and never changes.
    #[test]
    fn the_brief_semantics_block_is_much_smaller_than_the_full_one() {
        let brief = brief_semantics();
        let full = full_semantics();
        assert!(
            brief.len() * 3 < full.len(),
            "brief is {} bytes against full's {}; it is not earning its separate setting",
            brief.len(),
            full.len()
        );
        assert!(brief.len() < 700, "brief is {} bytes", brief.len());
        assert!(
            full.len() < SOFT_REPLY_BYTES,
            "full is {} bytes",
            full.len()
        );
    }

    /// The counts must come from the table, which is empty now that every defect it listed is
    /// fixed. A hardcoded "six of eight" was wrong once already; the table has since lost D1 to
    /// D5 and D7 to D9, gained D6 and D10 to D12, and lost those four as well, which is why it is
    /// read and not written down. The tripwire is kept, at the count the table now holds, so that
    /// a divergence added upstream makes this fail rather than quietly change the reply.
    #[test]
    fn the_divergence_counts_are_computed_and_not_written_down() {
        let brief = brief_semantics();
        let silent = SEMANTICS.silent_divergences().count();
        let total = SEMANTICS.divergences.len();
        assert_eq!(
            (silent, total),
            (0, 0),
            "the table changed; the reply follows it"
        );

        if total == 0 {
            // An empty table must say so in words. "0 of 0 can accept data the schema rejects:"
            // with nothing after the colon reads as a truncated reply, and a reader cannot tell
            // it from a renderer that failed.
            assert!(
                brief.contains("no known divergences from RFC 8610"),
                "{brief}"
            );
            assert!(!brief.contains("can accept data"), "{brief}");
        } else {
            assert!(
                brief.contains(&format!("{silent} of {total} can accept data")),
                "{brief}"
            );
        }
        for divergence in SEMANTICS.silent_divergences() {
            assert!(
                brief.contains(divergence.id),
                "{} missing: {brief}",
                divergence.id
            );
        }
    }

    #[test]
    fn semantics_can_be_turned_off_and_a_misspelling_is_a_request_error() {
        let mut params = demo("trace_demo_good.cbor");
        params["semantics"] = json!("none");
        let out = run(&config(), &params).expect("checkable");
        assert!(!out.contains("semantics:"), "{out}");

        params["semantics"] = json!("verbose");
        match run(&config(), &params).expect_err("not a setting") {
            ToolError::Request(e) => assert!(e.message.contains("\"full\""), "{}", e.message),
            ToolError::Failed(m) => panic!("a bad enum became an answer: {m}"),
        }
    }

    #[test]
    fn the_full_block_names_every_divergence_and_every_open_question() {
        let full = full_semantics();
        for divergence in SEMANTICS.divergences {
            assert!(full.contains(divergence.id), "{} missing", divergence.id);
            assert!(
                full.contains(divergence.reference),
                "{} reference",
                divergence.id
            );
        }
        for question in SEMANTICS.open_questions {
            assert!(full.contains(question.id), "{} missing", question.id);
        }
    }
}
