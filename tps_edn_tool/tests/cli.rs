/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Integration tests for the `edn-tool` CLI.
//!
//! Two obligations, and the first is the reason this file exists at all. Without `--json` this
//! tool's stdout *is* the converted document, so any stray byte on it -- a progress line, a
//! warning, a trailing newline that was not there before -- silently corrupts the output of
//! `edn-tool encode | edn-tool decode`. The tests below pin the bare invocations byte for byte so
//! that a later change to the envelope cannot reach the payload.
//!
//! The second is the envelope itself: one line of JSON on stdout, nothing on stderr, the same
//! shape whether the run succeeded or failed.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn edn_bin() -> Command {
    // Set by the test harness for the crate's `[[bin]]`.
    Command::new(env!("CARGO_BIN_EXE_edn-tool"))
}

/// Run `edn-tool` with `args` and no stdin, returning exit code, stdout and stderr.
///
/// stdout is kept as bytes: half of these tests are about binary CBOR on stdout, and decoding it
/// as UTF-8 would be the one thing that hides a regression in it.
fn run(args: &[&str]) -> (i32, Vec<u8>, String) {
    let output = edn_bin()
        .args(args)
        .output()
        .expect("failed to run edn-tool");
    (
        output.status.code().unwrap_or(-1),
        output.stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Run `edn-tool` with `args`, feeding `stdin` to it.
fn run_with_stdin(args: &[&str], stdin: &str) -> (i32, Vec<u8>, String) {
    let mut child = edn_bin()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn edn-tool");
    child
        .stdin
        .take()
        .expect("stdin was piped")
        .write_all(stdin.as_bytes())
        .expect("failed to write to stdin");
    let output = child
        .wait_with_output()
        .expect("failed to wait for edn-tool");
    (
        output.status.code().unwrap_or(-1),
        output.stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A file from the repository's shared `examples/` directory.
///
/// Shared with `cddl`'s own tests rather than copied in, so the two tools are demonstrably
/// reading the same bytes.
fn example(name: &str) -> String {
    format!("{}/../examples/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// A scratch path for a test that needs `--output`. Named per test, since tests run in parallel.
fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("edn_tool_test_{name}"))
}

/// Parse the one line of JSON `--json` promises, failing if it is not exactly one line.
fn response(stdout: &[u8]) -> serde_json::Value {
    let text = String::from_utf8(stdout.to_vec()).expect("a JSON response is UTF-8");
    let mut lines = text.lines();
    let line = lines.next().expect("a response");
    assert_eq!(lines.next(), None, "--json promises exactly one line");
    serde_json::from_str(line).expect("a JSON response")
}

// ─── The payload, which must not move ─────────────────────────────────────────

/// The canonical rendering, pinned. `decode` is how a user reads a CBOR artifact by eye, so its
/// output is a published format even though nothing calls it one.
#[test]
fn bare_decode_writes_the_canonical_edn_and_a_trailing_newline() {
    let (code, stdout, stderr) = run(&["decode", &example("trace_demo_good.cbor")]);
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(
        String::from_utf8(stdout).expect("EDN is UTF-8"),
        "{1:\"demo-report\",2:[{1:\"boot\",2:h'0a0b0c0d',3:0},\
         {1:\"kernel\",2:h'1a1b1c1d',3:1}],3:true}\n"
    );
}

#[test]
fn bare_encode_writes_raw_binary_to_stdout() {
    let (code, stdout, stderr) = run_with_stdin(&["encode"], "[1, 2, 3]");
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(stdout, vec![0x83, 0x01, 0x02, 0x03]);
}

/// The pipeline in `README.md`, which is the tool's advertised use and the thing a stray byte on
/// stdout would break.
#[test]
fn encode_and_decode_compose_in_a_pipeline() {
    let (_, cbor, _) = run_with_stdin(&["encode"], "[1, 2, 3]");
    let path = scratch("pipeline.cbor");
    std::fs::write(&path, &cbor).expect("write scratch");

    let (code, stdout, _) = run(&["decode", &path.to_string_lossy()]);
    assert_eq!(code, 0);
    assert_eq!(String::from_utf8(stdout).expect("UTF-8"), "[1,2,3]\n");
    let _ = std::fs::remove_file(&path);
}

/// `--output` must land the same bytes with and without `--json`, in both directions. The
/// envelope is allowed to change what reaches *stdout*; it is not allowed to change the artifact.
#[test]
fn the_written_file_is_identical_with_and_without_json() {
    for (command, input, suffix) in [
        ("decode", example("trace_demo_good.cbor"), "edn"),
        ("encode", example("test.edn"), "cbor"),
    ] {
        let plain = scratch(&format!("plain.{suffix}"));
        let envelope = scratch(&format!("envelope.{suffix}"));

        let (code, stdout, _) = run(&[command, &input, "-o", &plain.to_string_lossy()]);
        assert_eq!(code, 0);
        assert!(stdout.is_empty(), "{command}: -o leaves stdout empty");

        let target = envelope.to_string_lossy().into_owned();
        let (code, stdout, _) = run(&["--json", command, &input, "-o", &target]);
        assert_eq!(code, 0);
        let value = response(&stdout);
        assert_eq!(value["output"], envelope.to_string_lossy().into_owned());

        assert_eq!(
            std::fs::read(&plain).expect("plain output"),
            std::fs::read(&envelope).expect("envelope output"),
            "{command} wrote different bytes under --json"
        );
        let _ = std::fs::remove_file(&plain);
        let _ = std::fs::remove_file(&envelope);
    }
}

// ─── The envelope ─────────────────────────────────────────────────────────────

/// The two sizes are the reason the flag exists: this file is 196,333 bytes of CBOR and 382,107
/// bytes of notation, roughly 95,000 tokens, while the repository's signed-claims example is 349
/// and 698. Nothing about a CBOR file says which of those a caller is about to render. Both
/// numbers are pinned rather than bounded: the ratio is the finding, and a bound of "at least
/// double" would have been wrong here -- it is 1.95.
#[test]
fn decode_json_reports_both_sizes_without_inlining_the_document() {
    let out = scratch("sizes.edn");
    let (code, stdout, stderr) = run(&[
        "--json",
        "decode",
        &example("large_uint_array.cbor"),
        "-o",
        &out.to_string_lossy(),
    ]);
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");

    let value = response(&stdout);
    assert_eq!(value["ok"], true);
    assert_eq!(value["command"], "decode");
    assert_eq!(value["bytes"], 196_333);
    assert_eq!(value["edn_bytes"], 382_107);
    assert!(
        value["edn"].is_null(),
        "with -o the document is in the file, not the response"
    );

    // `edn_bytes` counts the notation; the file adds the trailing newline of a text stream.
    let written = std::fs::metadata(&out).expect("output file").len();
    assert_eq!(written, value["edn_bytes"].as_u64().expect("a size") + 1);
    let _ = std::fs::remove_file(&out);
}

#[test]
fn decode_json_inlines_the_edn_when_there_is_nowhere_else_to_put_it() {
    let (code, stdout, stderr) = run(&["--json", "decode", &example("trace_demo_good.cbor")]);
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");

    let value = response(&stdout);
    assert_eq!(value["bytes"], 50);
    assert_eq!(value["output"], serde_json::Value::Null);
    assert_eq!(
        value["input"],
        example("trace_demo_good.cbor"),
        "the input is echoed, so a response identifies itself"
    );

    let edn = value["edn"].as_str().expect("the document");
    assert!(edn.starts_with("{1:\"demo-report\""), "{edn}");
    assert!(
        !edn.ends_with('\n'),
        "the inline string carries notation, not a text stream: {edn:?}"
    );
    assert_eq!(
        edn.len(),
        value["edn_bytes"].as_u64().expect("a size") as usize
    );
}

/// `encode --json` must not put binary on stdout, because stdout is the envelope there. The hex
/// is round-trippable, which is what makes the field usable rather than merely informative.
#[test]
fn encode_json_reports_hex_that_decodes_back_to_the_same_document() {
    let (code, stdout, stderr) = run(&["--json", "encode", &example("test.edn")]);
    assert_eq!(code, 0);
    assert!(stderr.is_empty(), "stderr: {stderr}");

    let value = response(&stdout);
    let hex = value["cbor_hex"].as_str().expect("the bytes");
    let bytes = value["bytes"].as_u64().expect("a size") as usize;
    assert_eq!(hex.len(), bytes * 2, "unspaced hex, two characters a byte");
    assert!(
        hex.chars().all(|c| c.is_ascii_hexdigit()) && !hex.chars().any(|c| c.is_ascii_uppercase()),
        "lowercase hex and nothing else: {hex}"
    );

    let cbor: Vec<u8> = (0..bytes)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex"))
        .collect();
    let path = scratch("fromhex.cbor");
    std::fs::write(&path, &cbor).expect("write scratch");

    let (code, stdout, _) = run(&["--json", "decode", &path.to_string_lossy()]);
    assert_eq!(code, 0);
    let decoded = response(&stdout);
    assert_eq!(decoded["bytes"], bytes);
    assert!(
        decoded["edn"]
            .as_str()
            .expect("the document")
            .starts_with("{10:h'01020304'"),
        "{}",
        decoded["edn"]
    );
    let _ = std::fs::remove_file(&path);
}

/// `null` rather than an invented name, so a caller cannot mistake a pipeline for a file.
#[test]
fn a_document_read_from_stdin_has_no_input_path() {
    let (code, stdout, _) = run_with_stdin(&["--json", "encode"], "[1, 2, 3]");
    assert_eq!(code, 0);
    let value = response(&stdout);
    assert_eq!(value["input"], serde_json::Value::Null);
    assert_eq!(value["cbor_hex"], "83010203");
    assert_eq!(value["bytes"], 4);
    assert_eq!(value["edn_bytes"], 9);
}

/// `global = true`, following the four global options on `cddl`'s `Cli`. A caller that has to
/// remember where the flag goes gets it wrong once and reads binary as JSON.
#[test]
fn the_flag_is_accepted_on_either_side_of_the_subcommand() {
    let before = run(&["--json", "decode", &example("trace_demo_good.cbor")]);
    let after = run(&["decode", "--json", &example("trace_demo_good.cbor")]);
    assert_eq!(before.0, 0);
    assert_eq!(before.1, after.1);
}

// ─── Failures ─────────────────────────────────────────────────────────────────

/// A failure is an envelope on stdout with a stable `kind`, so a caller reads one line from one
/// stream whatever happened. The `message` is for a human and may be reworded; the `kind` is the
/// part worth branching on.
#[test]
fn every_failure_is_an_envelope_on_stdout_with_a_stable_kind() {
    // Malformed EDN.
    let (code, stdout, stderr) = run_with_stdin(&["--json", "encode"], "[1, 2, ");
    assert_eq!(code, 1);
    assert!(stderr.is_empty(), "--json leaves stderr empty: {stderr}");
    let value = response(&stdout);
    assert_eq!(value["ok"], false);
    assert_eq!(value["command"], "encode");
    assert_eq!(value["error"]["kind"], "edn-parse");

    // EDN handed to `decode`: valid UTF-8, not valid CBOR. Reported as a decode failure rather
    // than as a rendering one, even though it reaches us through the diagnostic writer.
    let (code, stdout, stderr) = run(&["--json", "decode", &example("test.edn")]);
    assert_eq!(code, 1);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(response(&stdout)["error"]["kind"], "cbor-decode");

    // A missing file.
    let missing = scratch("no_such_file.cbor");
    let (code, stdout, stderr) = run(&["--json", "decode", &missing.to_string_lossy()]);
    assert_eq!(code, 1);
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let value = response(&stdout);
    assert_eq!(value["error"]["kind"], "io");
    assert!(
        value["error"]["message"]
            .as_str()
            .expect("a message")
            .contains(&missing.to_string_lossy().into_owned()),
        "an I/O failure names the file it was about: {}",
        value["error"]["message"]
    );
}

/// Without `--json` a failure stays on stderr with a zero-length stdout, so a pipeline sees no
/// partial document.
#[test]
fn a_bare_failure_leaves_stdout_empty() {
    let (code, stdout, stderr) = run_with_stdin(&["encode"], "[1, 2, ");
    assert_eq!(code, 1);
    assert!(stdout.is_empty(), "no partial payload");
    assert_eq!(stderr, "error: EDN parse error: unexpected end of input\n");
}

/// The path is attached by `edn-tool`, not by `std::fs`, which reports only the `errno` text --
/// so `decode a.cbor -o b.edn` used to be able to say "No such file or directory" about either.
#[test]
fn an_unwritable_output_names_the_output() {
    let out = scratch("no_such_directory/x.edn");
    let (code, _, stderr) = run(&[
        "decode",
        &example("trace_demo_good.cbor"),
        "-o",
        &out.to_string_lossy(),
    ]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains(&out.to_string_lossy().into_owned()),
        "stderr: {stderr}"
    );
}
