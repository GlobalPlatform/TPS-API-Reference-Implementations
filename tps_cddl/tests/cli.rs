/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Integration tests for the `cddl validate` CLI subcommand.
//!
//! Each test invokes the compiled binary against a fixture file and checks
//! exit code and output.

use std::process::Command;

fn cddl_bin() -> Command {
    // Use the binary built by cargo; CARGO_BIN_EXE_cddl is set by the test harness.
    Command::new(env!("CARGO_BIN_EXE_cddl"))
}

fn run(args: &[&str]) -> (i32, String, String) {
    let output = cddl_bin()
        .args(args)
        .output()
        .expect("failed to run cddl binary");
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (code, stdout, stderr)
}

fn fixture(name: &str) -> String {
    format!("tests/fixtures/{name}")
}

// ─── Valid documents ──────────────────────────────────────────────────────────

#[test]
fn valid_file_exits_zero() {
    let (code, stdout, _) = run(&["validate", &fixture("valid_person.cddl")]);
    assert_eq!(code, 0, "expected exit 0 for valid file");
    assert!(stdout.contains("ok"), "expected 'ok' in output");
}

#[test]
fn valid_file_quiet_exits_zero_no_output() {
    let (code, stdout, stderr) = run(&["validate", "--quiet", &fixture("valid_person.cddl")]);
    assert_eq!(code, 0);
    assert!(stdout.is_empty(), "expected no stdout with --quiet");
    assert!(stderr.is_empty(), "expected no stderr with --quiet");
}

#[test]
fn valid_file_dump_ast_contains_rule_name() {
    let (code, stdout, _) = run(&["validate", "--dump-ast", &fixture("valid_person.cddl")]);
    assert_eq!(code, 0);
    assert!(stdout.contains("person"), "expected rule name in AST dump");
}

// ─── Parse errors ─────────────────────────────────────────────────────────────

#[test]
fn parse_error_exits_one() {
    let (code, _, stderr) = run(&["validate", &fixture("error_parse.cddl")]);
    assert_eq!(code, 1, "expected exit 1 for parse error");
    assert!(!stderr.is_empty(), "expected error message on stderr");
}

#[test]
fn parse_error_quiet_exits_one_no_output() {
    let (code, stdout, stderr) = run(&["validate", "--quiet", &fixture("error_parse.cddl")]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

// ─── Semantic errors ──────────────────────────────────────────────────────────

#[test]
fn undefined_name_exits_one() {
    let (code, _, stderr) = run(&["validate", &fixture("error_undefined.cddl")]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("undefined name"),
        "expected undefined-name message"
    );
}

#[test]
fn duplicate_definition_exits_one() {
    let (code, _, stderr) = run(&["validate", &fixture("error_duplicate.cddl")]);
    assert_eq!(code, 1);
    assert!(stderr.contains("redefined"), "expected redefined message");
}

// ─── Warnings ─────────────────────────────────────────────────────────────────

#[test]
fn unknown_ctlop_warns_exits_zero() {
    let (code, _, stderr) = run(&["validate", &fixture("warn_unknown_ctlop.cddl")]);
    assert_eq!(code, 0, "warning should not cause non-zero exit");
    assert!(
        stderr.contains("unknown control operator"),
        "expected warning text"
    );
}

#[test]
fn rfc9165_flag_suppresses_unknown_ctlop_warning() {
    let (code, _, stderr) = run(&["--rfc9165", "validate", &fixture("warn_unknown_ctlop.cddl")]);
    assert_eq!(code, 0);
    assert!(
        !stderr.contains("unknown control operator"),
        "warning should be suppressed"
    );
}

#[test]
fn all_extensions_flag_suppresses_unknown_ctlop_warning() {
    let (code, _, stderr) = run(&[
        "--all-extensions",
        "validate",
        &fixture("warn_unknown_ctlop.cddl"),
    ]);
    assert_eq!(code, 0);
    assert!(!stderr.contains("unknown control operator"));
}

// ─── Missing file ─────────────────────────────────────────────────────────────

#[test]
fn missing_file_exits_one() {
    let (code, _, stderr) = run(&["validate", "nonexistent.cddl"]);
    assert_eq!(code, 1);
    assert!(
        !stderr.is_empty(),
        "expected error message for missing file"
    );
}

// ─── check-cbor subcommand ────────────────────────────────────────────────────

#[test]
fn check_cbor_valid_binary_exits_zero() {
    let (code, stdout, _) = run(&[
        "check-cbor",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.cbor"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.contains("ok"));
}

#[test]
fn check_cbor_valid_hex_exits_zero() {
    let (code, stdout, _) = run(&[
        "check-cbor",
        "--hex",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.hex"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.contains("ok"));
}

#[test]
fn check_cbor_mismatch_exits_one() {
    let (code, _, stderr) = run(&[
        "check-cbor",
        &fixture("valid_person.cddl"),
        &fixture("mismatch_person.cbor"),
    ]);
    assert_eq!(code, 1);
    assert!(!stderr.is_empty(), "expected mismatch message");
}

#[test]
fn check_cbor_invalid_schema_exits_one() {
    let (code, _, _) = run(&[
        "check-cbor",
        &fixture("error_undefined.cddl"),
        &fixture("valid_person.cbor"),
    ]);
    assert_eq!(code, 1);
}

#[test]
fn check_cbor_quiet_flag_suppresses_output() {
    let (code, stdout, stderr) = run(&[
        "check-cbor",
        "--quiet",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.cbor"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn check_cbor_mismatch_quiet_exits_one_no_output() {
    let (code, stdout, stderr) = run(&[
        "check-cbor",
        "--quiet",
        &fixture("valid_person.cddl"),
        &fixture("mismatch_person.cbor"),
    ]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

// ─── check-json subcommand ────────────────────────────────────────────────────

#[test]
fn check_json_valid_exits_zero() {
    let (code, stdout, _) = run(&[
        "check-json",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.json"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.contains("ok"));
}

#[test]
fn check_json_mismatch_exits_one() {
    let (code, _, stderr) = run(&[
        "check-json",
        &fixture("valid_person.cddl"),
        &fixture("mismatch_person.json"),
    ]);
    assert_eq!(code, 1);
    assert!(!stderr.is_empty(), "expected mismatch message");
}

#[test]
fn check_json_invalid_json_exits_one() {
    let (code, _, stderr) = run(&[
        "check-json",
        &fixture("valid_person.cddl"),
        &fixture("invalid.json"),
    ]);
    assert_eq!(code, 1);
    assert!(
        !stderr.is_empty(),
        "expected error message for invalid JSON"
    );
}

#[test]
fn check_json_quiet_suppresses_output() {
    let (code, stdout, stderr) = run(&[
        "check-json",
        "--quiet",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.json"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

#[test]
fn check_json_mismatch_quiet_exits_one_no_output() {
    let (code, stdout, stderr) = run(&[
        "check-json",
        "--quiet",
        &fixture("valid_person.cddl"),
        &fixture("mismatch_person.json"),
    ]);
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(stderr.is_empty());
}

// ─── gen-encoder subcommand ───────────────────────────────────────────────────

#[test]
fn gen_encoder_exits_zero() {
    let (code, _, _) = run(&["gen-encoder", &fixture("gen_decoder_basic.cddl")]);
    assert_eq!(code, 0);
}

#[test]
fn gen_encoder_stdout_contains_struct() {
    let (code, stdout, _) = run(&["gen-encoder", &fixture("gen_decoder_basic.cddl")]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("struct Person"),
        "expected struct Person in output: {stdout}"
    );
}

#[test]
fn gen_encoder_stdout_contains_encode_item_impl() {
    let (code, stdout, _) = run(&["gen-encoder", &fixture("gen_decoder_basic.cddl")]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("EncodeItem"),
        "expected EncodeItem impl in output: {stdout}"
    );
}

#[test]
fn gen_encoder_invalid_schema_exits_one() {
    let (code, _, _) = run(&["gen-encoder", &fixture("error_undefined.cddl")]);
    assert_eq!(code, 1);
}

#[test]
fn gen_encoder_rule_filter() {
    let (code, stdout, _) = run(&[
        "gen-encoder",
        "--rule",
        "person",
        &fixture("gen_decoder_basic.cddl"),
    ]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("struct Person"),
        "expected Person: {stdout}"
    );
    assert!(
        !stdout.contains("struct Coords"),
        "should not contain Coords: {stdout}"
    );
    assert!(
        !stdout.contains("enum Id"),
        "should not contain Id: {stdout}"
    );
}

#[test]
fn gen_encoder_output_file() {
    let out_path = std::env::temp_dir().join("cddl_test_gen_encoder.rs");
    let out_path_str = out_path.to_string_lossy().into_owned();
    let (code, stdout, _) = run(&[
        "gen-encoder",
        "--output",
        &out_path_str,
        &fixture("gen_decoder_basic.cddl"),
    ]);
    assert_eq!(code, 0);
    assert!(
        stdout.is_empty(),
        "stdout should be empty when --output is given"
    );
    let content = std::fs::read_to_string(&out_path).expect("output file not created");
    assert!(
        content.contains("struct Person"),
        "file should contain struct Person"
    );
    let _ = std::fs::remove_file(&out_path);
}

#[test]
fn gen_decoder_exits_zero() {
    let (code, _, _) = run(&["gen-decoder", &fixture("gen_decoder_basic.cddl")]);
    assert_eq!(code, 0);
}

#[test]
fn gen_decoder_stdout_contains_struct() {
    let (code, stdout, _) = run(&["gen-decoder", &fixture("gen_decoder_basic.cddl")]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("struct Person"),
        "expected struct Person in output"
    );
}

#[test]
fn gen_decoder_invalid_schema_exits_one() {
    let (code, _, _) = run(&["gen-decoder", &fixture("error_undefined.cddl")]);
    assert_eq!(code, 1);
}

#[test]
fn gen_decoder_rule_filter() {
    let (code, stdout, _) = run(&[
        "gen-decoder",
        "--rule",
        "person",
        &fixture("gen_decoder_basic.cddl"),
    ]);
    assert_eq!(code, 0);
    assert!(stdout.contains("struct Person"), "expected Person");
    assert!(
        !stdout.contains("struct Coords"),
        "should not contain Coords"
    );
    assert!(!stdout.contains("enum Id"), "should not contain Id");
}

#[test]
fn gen_decoder_output_file() {
    let out_path = std::env::temp_dir().join("cddl_test_gen_decoder.rs");
    let out_path_str = out_path.to_string_lossy().into_owned();
    let (code, stdout, _) = run(&[
        "gen-decoder",
        "--output",
        &out_path_str,
        &fixture("gen_decoder_basic.cddl"),
    ]);
    assert_eq!(code, 0);
    assert!(
        stdout.is_empty(),
        "stdout should be empty when --output is given"
    );
    let content = std::fs::read_to_string(&out_path).expect("output file not created");
    assert!(
        content.contains("struct Person"),
        "file should contain struct Person"
    );
    let _ = std::fs::remove_file(&out_path);
}

// ─── Modules (`--include-path`) ───────────────────────────────────────────────
//
// A CLI-level ambiguous-match test is deliberately not included here, for the same
// cross-platform-fixture reason as the unit test in `src/modules.rs` (Step 9.3):
// this repo's filesystem (Windows/NTFS in particular) cannot reliably host two
// committed fixtures whose names differ only by case. That guarantee is covered by
// the pure, filesystem-free unit test instead.

#[cfg(feature = "modules")]
#[test]
fn modules_file_validates_via_include_path() {
    let (code, stdout, stderr) = run(&[
        "validate",
        "--include-path",
        "tests/fixtures/modules_cli/uses_include_path",
        &fixture("modules_cli/uses_include_path/mydata.cddl"),
    ]);
    assert_eq!(code, 0, "expected exit 0, stderr: {stderr}");
    assert!(stdout.contains("ok"), "expected 'ok' in output: {stdout}");
}

#[cfg(feature = "modules")]
#[test]
fn modules_missing_module_exits_one() {
    let (code, _, stderr) = run(&[
        "validate",
        &fixture("modules_cli/missing_module/mydata.cddl"),
    ]);
    assert_eq!(code, 1, "expected exit 1, stderr: {stderr}");
    assert!(
        stderr.contains("does_not_exist"),
        "expected the missing module's name in stderr: {stderr}"
    );
    assert!(
        stderr.contains("searched") || stderr.contains("not found"),
        "expected the searched directories to be named in stderr: {stderr}"
    );
}

#[cfg(feature = "modules")]
#[test]
fn modules_circular_import_exits_one() {
    let (code, _, stderr) = run(&[
        "validate",
        "--include-path",
        "tests/fixtures/modules_cli/circular",
        &fixture("modules_cli/circular/cycle_a.cddl"),
    ]);
    assert_eq!(code, 1, "expected exit 1, stderr: {stderr}");
    assert!(
        stderr.contains("cycle_a") && stderr.contains("cycle_b"),
        "expected the cycle to be named in stderr: {stderr}"
    );
}

#[cfg(feature = "modules")]
#[test]
fn modules_malformed_directive_warns_exits_zero() {
    let (code, _, stderr) = run(&[
        "validate",
        &fixture("modules_cli/malformed_directive/mydata.cddl"),
    ]);
    assert_eq!(code, 0, "malformed directive should warn, not error");
    assert!(
        stderr.contains("malformed"),
        "expected malformed-directive warning text: {stderr}"
    );
}

// ─── JSON output ──────────────────────────────────────────────────────────────

/// A file from the repository-root `examples/` directory.
///
/// Absolute, via `CARGO_MANIFEST_DIR`, because these live outside the crate. `fixture` above can
/// stay relative only because the harness runs with the crate directory as the working directory.
fn example(name: &str) -> String {
    format!("{}/../examples/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// Parses a response, insisting it is exactly one line.
///
/// The one-line shape is part of the interface: a caller reading the pipe takes a whole response
/// without counting braces, and several runs concatenate into a log that stays parseable a line at
/// a time. A newline inside the response would break both.
fn response(stdout: &str) -> serde_json::Value {
    let line = stdout.strip_suffix('\n').unwrap_or(stdout);
    assert!(
        !line.contains('\n'),
        "a response is one line of JSON, got:\n{stdout}"
    );
    serde_json::from_str(line).unwrap_or_else(|e| panic!("not JSON: {e}\n{stdout}"))
}

fn trace_demo() -> (i32, String, String) {
    run(&[
        "check-cbor",
        "--json",
        &example("trace_demo.cddl"),
        &example("trace_demo_bad.cbor"),
    ])
}

/// The capability the prose output does not have: which rule failed, at which path, over which
/// bytes of the input. A byte offset is the one part a caller cannot work out for itself.
#[test]
fn check_cbor_json_names_the_rule_path_and_byte_offset() {
    let (code, stdout, stderr) = trace_demo();
    assert_eq!(code, 1, "the document does not match the schema");
    assert!(
        stderr.is_empty(),
        "--json puts everything on stdout: {stderr}"
    );

    let r = response(&stdout);
    assert_eq!(r["command"], "check-cbor");
    assert_eq!(r["ok"], true, "the run succeeded; the verdict is `valid`");
    assert_eq!(r["valid"], false);
    assert_eq!(r["start_rule"]["name"], "Report");
    assert_eq!(
        r["start_rule"]["defaulted"], true,
        "no --rule was given, so the first rule in document order was used"
    );
    assert_eq!(r["mismatches"][0]["path"], "Report");

    // The deepest failing attempt. The path and rule name are pinned deliberately: locating the
    // failure this precisely is the whole point of the subcommand, so a change in either is a
    // change a reader of this test should have to acknowledge.
    let first = &r["failures"]["events"][0];
    assert_eq!(first["rule"], "uint");
    assert_eq!(first["path"], "Report.2[1].3");
    let (start, end) = (
        first["cbor"]["start"].as_u64().expect("a byte offset"),
        first["cbor"]["end"].as_u64().expect("a byte offset"),
    );
    assert!(start < end, "a non-empty byte range, got {start}..{end}");
    assert!(
        end <= r["bytes"].as_u64().expect("input length"),
        "the range is within the input"
    );

    let depths: Vec<u64> = r["failures"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|e| e["depth"].as_u64().expect("a depth"))
        .collect();
    assert!(
        depths.windows(2).all(|w| w[0] >= w[1]),
        "deepest first, got {depths:?}"
    );
}

/// A verdict arrives with the reading that produced it. RFC 8610 does not settle how a matcher
/// resolves a group choice or assigns map entries, so a bare `valid` invites exactly the over-trust
/// the block prevents — and that is true now that no divergence from RFC 8610 is open, because the
/// open *questions* are what remain and they are the reason the engine has a reading to report at
/// all. The empty `divergences` array is itself the thing being checked: a caller that sees no key
/// cannot tell "none known" from "not reported".
#[test]
fn check_cbor_json_reports_what_the_engine_means_by_matching() {
    let (_, stdout, _) = trace_demo();
    let semantics = response(&stdout)["semantics"].clone();

    assert_eq!(semantics["engine"], "tps_cddl::cbor_check");
    assert!(
        semantics["policy"]
            .as_str()
            .expect("a policy name")
            .contains("ONE_PASS"),
        "got {}",
        semantics["policy"]
    );
    assert!(
        semantics["divergences"]
            .as_array()
            .expect("the divergences key, present even with nothing to report")
            .is_empty(),
        "none of CBOR_CHECK_DEFECTS.md's twelve defects is open, got {}",
        semantics["divergences"]
    );
    assert!(
        !semantics["open_questions"]
            .as_array()
            .expect("open questions")
            .is_empty()
    );
}

/// `json_check` is a different matcher, and nobody has established how it reads the same
/// undetermined questions. Reporting the CBOR engine's block here would be a claim about code it
/// was not read from.
#[test]
fn check_json_json_does_not_borrow_the_cbor_engines_semantics() {
    let (code, stdout, _) = run(&[
        "check-json",
        "--json",
        &fixture("valid_person.cddl"),
        &fixture("mismatch_person.json"),
    ]);
    assert_eq!(code, 1);

    let r = response(&stdout);
    assert_eq!(r["valid"], false);
    assert!(!r["mismatches"].as_array().expect("mismatches").is_empty());
    assert!(
        r["semantics"].is_null(),
        "null, and present: a caller parsing both commands sees the same key set"
    );
}

#[test]
fn a_valid_document_is_reported_valid() {
    let (code, stdout, _) = run(&[
        "check-cbor",
        "--json",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.cbor"),
    ]);
    assert_eq!(code, 0);

    let r = response(&stdout);
    assert_eq!(r["valid"], true);
    assert_eq!(r["mismatches"].as_array().expect("mismatches").len(), 0);
    assert_eq!(r["failures"]["total"], 0);
}

/// JSON *is* the output, so there is nothing for `--quiet` to suppress.
#[test]
fn json_overrides_quiet() {
    let (code, stdout, stderr) = run(&[
        "check-cbor",
        "--json",
        "--quiet",
        &fixture("valid_person.cddl"),
        &fixture("valid_person.cbor"),
    ]);
    assert_eq!(code, 0);
    assert!(stderr.is_empty());
    assert_eq!(response(&stdout)["valid"], true);
}

/// Three combinations where `--json` and the other flag both want stdout, or where honouring both
/// would put something unbounded in the middle of a response.
#[test]
fn json_refuses_the_flags_that_also_own_stdout() {
    for (args, wanted) in [
        (
            vec![
                "check-cbor",
                "--json",
                "--passthrough",
                &fixture("valid_person.cddl"),
                &fixture("valid_person.cbor"),
            ],
            "--passthrough",
        ),
        (
            vec![
                "validate",
                "--json",
                "--dump-ast",
                &fixture("valid_person.cddl"),
            ],
            "--dump-ast",
        ),
        (
            vec!["gen-decoder", "--json", &fixture("gen_decoder_basic.cddl")],
            "--output",
        ),
    ] {
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 1, "{wanted} should be refused");
        assert!(stderr.is_empty(), "{wanted}: {stderr}");

        let r = response(&stdout);
        assert_eq!(r["ok"], false);
        assert_eq!(r["error"]["kind"], "invalid-arguments");
        assert!(
            r["error"]["message"]
                .as_str()
                .expect("a message")
                .contains(wanted),
            "{wanted}: {}",
            r["error"]["message"]
        );
    }
}

/// A failure is reported where the successes are, so a caller reads one line from one stream
/// whatever happened, and distinguishes them by the exit code.
#[test]
fn a_tool_failure_is_an_envelope_on_stdout() {
    let (code, stdout, stderr) = run(&[
        "check-cbor",
        "--json",
        &fixture("valid_person.cddl"),
        "tests/fixtures/does_not_exist.cbor",
    ]);
    assert_eq!(code, 1);
    assert!(stderr.is_empty(), "nothing on stderr: {stderr}");

    let r = response(&stdout);
    assert_eq!(r["ok"], false);
    assert_eq!(r["error"]["kind"], "io");
    assert!(r["valid"].is_null(), "no verdict was reached");
}

/// A schema that will not parse reports the span the graphical render would have underlined, which
/// is the part of that render a caller cannot recover from the message text.
#[test]
fn a_parse_failure_carries_its_span() {
    let (code, stdout, _) = run(&["validate", "--json", &fixture("error_parse.cddl")]);
    assert_eq!(code, 1);

    let r = response(&stdout);
    assert_eq!(r["error"]["kind"], "cddl-parse");
    assert!(r["error"]["span"]["start"].is_u64());
    assert!(
        r["error"]["file"]
            .as_str()
            .expect("a filename")
            .ends_with("error_parse.cddl")
    );
}

/// Semantic diagnostics keep their span, line and column; the graphical render is the only thing
/// `--json` replaces.
#[test]
fn validate_json_reports_located_diagnostics() {
    let (code, stdout, _) = run(&["validate", "--json", &fixture("error_duplicate.cddl")]);
    assert_eq!(code, 1);

    let r = response(&stdout);
    assert_eq!(
        r["ok"], true,
        "the schema parsed; it is the schema that is wrong"
    );
    assert_eq!(r["valid"], false);

    let diag = &r["diagnostics"][0];
    assert_eq!(diag["level"], "error");
    assert!(diag["span"]["line"].as_u64().expect("a line") >= 1);
    assert!(diag["span"]["column"].as_u64().expect("a column") >= 1);
    assert!(diag["span"]["end"].as_u64() > diag["span"]["start"].as_u64());
}

/// A warning is not a failure: exit 0, `valid: true`, and the diagnostic still reported.
#[test]
fn validate_json_separates_warnings_from_errors() {
    let (code, stdout, _) = run(&["validate", "--json", &fixture("warn_unknown_ctlop.cddl")]);
    assert_eq!(code, 0);

    let r = response(&stdout);
    assert_eq!(r["valid"], true);
    assert_eq!(r["diagnostics"][0]["level"], "warning");
}

/// `features` is `null` rather than absent when it was not asked for, so the key set does not
/// change with the flags.
#[test]
fn validate_json_lists_features_only_on_request() {
    let (_, without, _) = run(&["validate", "--json", &fixture("valid_person.cddl")]);
    assert!(response(&without)["features"].is_null());

    let (_, with, _) = run(&[
        "validate",
        "--json",
        "--list-features",
        &fixture("valid_person.cddl"),
    ]);
    assert!(
        response(&with)["features"].is_array(),
        "an array, empty if the schema uses none"
    );
}

/// The generators report where the code went and how much of it there is, never the code itself.
#[test]
fn gen_decoder_json_summarises_the_file_it_wrote() {
    let out = std::env::temp_dir().join("cddl_json_gen_decoder.rs");
    let out = out.to_string_lossy().into_owned();
    let (code, stdout, _) = run(&[
        "gen-decoder",
        "--json",
        "--output",
        &out,
        &fixture("gen_decoder_basic.cddl"),
    ]);
    assert_eq!(code, 0);

    let r = response(&stdout);
    assert_eq!(r["ok"], true);
    assert_eq!(r["output"], out);
    assert_eq!(
        r["bytes"].as_u64().expect("a size"),
        std::fs::metadata(&out).expect("the file exists").len()
    );
    assert!(r["rule"].is_null(), "no --rule means every rule");
    assert!(
        !stdout.contains("tps_minicbor"),
        "the generated code stays out of the response"
    );

    std::fs::remove_file(&out).ok();
}

// ─── lint subcommand ──────────────────────────────────────────────────────────

/// The four determinism verdicts, each reachable from one fixture.
#[test]
fn lint_reports_every_determinism_verdict() {
    let (code, stdout, stderr) = run(&["lint", "--all", &fixture("lint_determinism.cddl")]);
    assert_eq!(code, 0, "lint findings are advice, not errors: {stderr}");
    assert!(stdout.contains("clean in `clean`"), "got: {stdout}");
    assert!(
        stdout.contains("pass-through-value in `pass_through`"),
        "got: {stdout}"
    );
    assert!(
        stdout.contains("runtime-sort in `runtime_sort`"),
        "got: {stdout}"
    );
    assert!(
        stdout.contains("mixed-keys in `mixed_keys`"),
        "got: {stdout}"
    );
    assert!(stdout.contains("4 maps checked"), "got: {stdout}");
}

/// Without `--all` a clean map is not mentioned, and the summary says so.
#[test]
fn lint_hides_the_clean_maps_by_default() {
    let (code, stdout, _) = run(&["lint", &fixture("lint_determinism.cddl")]);
    assert_eq!(code, 0);
    assert!(!stdout.contains("in `clean`"), "got: {stdout}");
    assert!(
        stdout.contains("3 with something to say (rerun with --all to see the rest)"),
        "got: {stdout}"
    );
}

/// Lint output is prose on stdout, not a diagnostic on stderr: these are not
/// errors, and one of the verdicts is good news.
#[test]
fn lint_keeps_stderr_clear() {
    let (_, _, stderr) = run(&["lint", "--all", &fixture("lint_determinism.cddl")]);
    assert!(stderr.is_empty(), "got: {stderr}");
}

#[test]
fn lint_quiet_says_nothing() {
    let (code, stdout, stderr) = run(&["lint", "--quiet", &fixture("lint_determinism.cddl")]);
    assert_eq!(code, 0);
    assert!(stdout.is_empty(), "got: {stdout}");
    assert!(stderr.is_empty(), "got: {stderr}");
}

#[test]
fn lint_json_carries_the_worst_verdict_and_a_span_per_report() {
    let (code, stdout, _) = run(&["lint", "--json", &fixture("lint_determinism.cddl")]);
    assert_eq!(code, 0);

    let r = response(&stdout);
    assert_eq!(r["ok"], true);
    assert_eq!(r["determinism"]["maps"], 4);
    assert_eq!(r["determinism"]["findings"], 3);
    // `mixed-keys` is the worst of the four, so it is the schema's verdict.
    assert_eq!(r["determinism"]["worst"], "mixed-keys");

    let reports = r["determinism"]["reports"]
        .as_array()
        .expect("an array of reports");
    assert_eq!(reports.len(), 3, "clean maps are omitted without --all");
    for report in reports {
        assert!(report["remedy"].is_string(), "every finding has a remedy");
        assert!(
            report["span"]["line"].as_u64().expect("a line") > 0,
            "got: {report}"
        );
    }
}

#[test]
fn lint_json_with_all_includes_the_clean_map_and_its_null_remedy() {
    let (code, stdout, _) = run(&["lint", "--json", "--all", &fixture("lint_determinism.cddl")]);
    assert_eq!(code, 0);

    let r = response(&stdout);
    let reports = r["determinism"]["reports"]
        .as_array()
        .expect("an array of reports");
    assert_eq!(reports.len(), 4);
    let clean = reports
        .iter()
        .find(|r| r["verdict"] == "clean")
        .expect("the clean map");
    assert!(clean["remedy"].is_null(), "nothing to remedy: {clean}");
    assert_eq!(clean["keys"]["literal"], 3);
    assert_eq!(clean["keys"]["runtime"], 0);
}

/// A schema with errors of its own is still rejected — the lint is advice about
/// drafting, not a replacement for validation.
#[test]
fn lint_rejects_a_schema_with_errors() {
    let (code, _, _) = run(&["lint", &fixture("error_undefined.cddl")]);
    assert_eq!(code, 1);
}

/// Good drafting is confirmed rather than passed over in silence, so a clean
/// run says something a reader can act on.
#[test]
fn lint_confirms_a_clean_schema() {
    let (code, stdout, _) = run(&["lint", &fixture("valid_person.cddl")]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("1 map checked, all with zero-cost deterministic encoding"),
        "got: {stdout}"
    );
}
