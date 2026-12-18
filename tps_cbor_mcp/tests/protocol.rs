/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! End-to-end protocol tests: the real binary, driven over a real pipe.
//!
//! The unit tests in `src/` cover message shaping against a handler. These cover the things only
//! the process can be wrong about, and each one is a way a session dies silently:
//!
//! 1. **stdout carries nothing but the protocol.** A banner, a warning or a stray `println!` on
//!    stdout is an unparseable message, and the client gives up on the server.
//! 2. **Replies arrive before the pipe closes.** A buffered writer that only flushes at exit
//!    deadlocks a client that is waiting for the reply to `initialize`.
//! 3. **A bad configuration stops the server**, rather than running with a policy the operator
//!    did not ask for.
//!
//! The per-tool tests at the end are the plan's own end-to-end checks, run here rather than by
//! hand. They go through the binary deliberately: a tool that works when called as a function and
//! not when called as a tool is the failure the unit tests cannot see, and the two COSE tools in
//! particular only mean anything with a real key store and a real artefact directory behind them.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_cbor-mcp")
}

/// A scratch directory of our own. Nothing here may touch the real configuration directory: the
/// user key store defaults under it, and `tps_cbor_ide/CLAUDE.md` warns that an interactive check
/// against it needs a backup first. Passing both directories explicitly means the default path is
/// never taken.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join("cbor-mcp-tests")
        .join(format!("{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// Feed `requests` to the binary, one per line, and collect what came back.
///
/// A write that fails with `BrokenPipe` is not a failure here. One of these tests asks the server
/// to *refuse to start*, so it exits while the requests are still being written and the kernel
/// closes the read end of the pipe underneath us; whether the write lands or gets `EPIPE` depends
/// on how the two processes happen to be scheduled, which under a loaded `cargo test --workspace`
/// went either way. The verdict never came from the write succeeding -- it comes from the exit
/// status, stdout and stderr that this returns -- so a closed pipe just means there is nothing
/// further to say and the remaining requests are dropped. Any other kind of write error is still a
/// panic, because it would mean something unexpected about the pipe rather than about the server.
fn session(name: &str, extra: &[&str], requests: &[&str]) -> (i32, String, String) {
    let dir = scratch(name);
    let mut command = Command::new(binary());
    command
        .arg("--agent-keys")
        .arg(dir.join("agent-keys"))
        .arg("--artefact-dir")
        .arg(dir.join("artifacts"))
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().expect("the binary runs");
    {
        let stdin = child.stdin.as_mut().expect("a pipe");
        for request in requests {
            match writeln!(stdin, "{request}") {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => break,
                Err(e) => panic!("writing to the server: {e}"),
            }
        }
    }
    // Dropping stdin closes the pipe, which is how a client shuts the server down.
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("the server exits");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("stdout is UTF-8"),
        String::from_utf8(output.stderr).expect("stderr is UTF-8"),
    )
}

/// Run the binary as a command line rather than as a server, with no stdin at all.
///
/// A separate helper from [`session`] on purpose: these invocations take no protocol input, and a
/// `key` command that only worked when something was feeding it stdin would be a server in
/// disguise.
fn cli(name: &str, args: &[&str]) -> (i32, String, String) {
    let dir = scratch(name);
    let output = Command::new(binary())
        .arg("--agent-keys")
        .arg(dir.join("agent-keys"))
        .arg("--user-keys-dir")
        .arg(dir.join("user-keys"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).expect("stdout is UTF-8"),
        String::from_utf8(output.stderr).expect("stderr is UTF-8"),
    )
}

/// Parse stdout as one JSON value per line, asserting there is nothing else there.
fn messages(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("stdout must be protocol only, got {line:?}: {e}"))
        })
        .collect()
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#;
const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

/// The plan's end-to-end check for this step, run as a test rather than by hand.
#[test]
fn a_handshake_then_tools_list_returns_the_five_tools() {
    let (status, stdout, _) = session("handshake", &[], &[INITIALIZE, INITIALIZED, LIST]);
    assert_eq!(status, 0, "a closed pipe is a clean exit");

    let replies = messages(&stdout);
    assert_eq!(
        replies.len(),
        2,
        "two requests and one notification make two replies: {stdout}"
    );

    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "cbor-mcp");

    assert_eq!(replies[1]["id"], 2);
    let tools = replies[1]["result"]["tools"]
        .as_array()
        .expect("a tool array");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(
        names,
        [
            "cbor_inspect",
            "cddl_check",
            "cddl_corpus_search",
            "cose_sign",
            "cose_verify"
        ]
    );
}

/// The startup banner is useful and must not be on stdout. This is the failure mode that is
/// hardest to spot by hand, because a server that prints one line too many works perfectly until
/// a client parses it.
#[test]
fn the_banner_is_on_stderr_and_stdout_holds_only_replies() {
    let (_, stdout, stderr) = session("banner", &[], &[INITIALIZE]);
    assert_eq!(messages(&stdout).len(), 1, "one request, one reply");
    assert!(
        stderr.contains("agent keys") && stderr.contains("user keys"),
        "the operator must be told the policy: {stderr}"
    );
    assert!(
        stderr.contains("hidden"),
        "the default must be stated, not assumed: {stderr}"
    );
}

/// Without `--user-keys` nothing may suggest the user store is reachable. Asserted against the
/// store's real path rather than a likeness of it, so that the test is about this machine's
/// configuration and not about a string that happens not to appear.
#[test]
fn by_default_no_user_keystore_path_appears_anywhere() {
    let Some(user_store) = tps_cbor_core::settings::default_config_dir().map(|d| d.join("keys"))
    else {
        return; // No configuration directory on this platform; there is no store to leak.
    };
    let user_store = user_store.display().to_string();

    let (_, stdout, stderr) = session("default-deny", &[], &[INITIALIZE, LIST]);
    for (stream, text) in [("stdout", &stdout), ("stderr", &stderr)] {
        assert!(
            !text.contains(&user_store),
            "{stream} names the user key store: {text}"
        );
    }
}

/// An allowlisted alias is named back to the operator on stderr, so the policy can be read off
/// the log, and still appears nowhere in the protocol stream.
#[test]
fn an_allowlist_is_reported_to_the_operator_and_not_to_the_client() {
    let (status, stdout, stderr) = session(
        "allowlist",
        &["--user-keys=allow:es256-test"],
        &[INITIALIZE, LIST],
    );
    assert_eq!(status, 0);
    assert!(stderr.contains("1 allowed: es256-test"), "{stderr}");
    assert!(
        !stdout.contains("es256-test"),
        "an alias is not the client's business: {stdout}"
    );
}

/// A misconfigured allowlist must stop the server. Running with a policy narrower *or* wider than
/// the operator wrote is worse than not running: they would not find out until a tool call
/// failed, hours of transcript later.
#[test]
fn a_bad_user_keys_policy_refuses_to_start() {
    for policy in ["--user-keys=all", "--user-keys=allow:../keys/secret"] {
        let (status, stdout, stderr) = session("bad-policy", &[policy], &[INITIALIZE]);
        assert_ne!(status, 0, "{policy} started the server");
        assert!(stdout.is_empty(), "{policy} answered a request: {stdout}");
        assert!(!stderr.is_empty(), "{policy} failed silently");
    }
}

/// A reply must be readable before the server exits, or a client blocks forever on the handshake.
/// Checked by keeping the pipe open and reading the first line.
#[test]
fn a_reply_is_flushed_before_the_next_request_is_sent() {
    use std::io::{BufRead, BufReader};

    let dir = scratch("flush");
    let mut child = Command::new(binary())
        .arg("--agent-keys")
        .arg(dir.join("agent-keys"))
        .arg("--artefact-dir")
        .arg(dir.join("artifacts"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the binary runs");

    let mut stdin = child.stdin.take().expect("a pipe");
    let mut stdout = BufReader::new(child.stdout.take().expect("a pipe"));

    writeln!(stdin, "{INITIALIZE}").expect("the server is reading");
    stdin.flush().expect("flushed");

    let mut line = String::new();
    stdout.read_line(&mut line).expect("a reply arrives");
    let reply: Value = serde_json::from_str(&line).expect("one JSON message");
    assert_eq!(reply["id"], 1, "{line}");

    // Still alive and still answering, with the pipe never closed in between.
    writeln!(stdin, "{LIST}").expect("the server is still reading");
    stdin.flush().expect("flushed");
    line.clear();
    stdout.read_line(&mut line).expect("a second reply arrives");
    let reply: Value = serde_json::from_str(&line).expect("one JSON message");
    assert_eq!(reply["id"], 2, "{line}");

    drop(stdin);
    child.wait().expect("the server exits");
}

/// A malformed line gets `id: null` and does not end the session, so one bad message from a
/// client does not cost it the server.
#[test]
fn a_malformed_message_is_answered_and_the_session_survives() {
    let (status, stdout, _) = session("malformed", &[], &["{not json", INITIALIZE, LIST]);
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[0]["id"], Value::Null);
    assert_eq!(replies[1]["id"], 1, "the session continued");
    assert!(replies[2]["result"]["tools"].is_array());
}

/// A repo fixture, as the absolute path a tool argument takes.
fn example(name: &str) -> String {
    format!("{}/../examples/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// One `tools/call` line, with `arguments` built from a JSON object literal.
fn call(id: u32, name: &str, arguments: Value) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
    .to_string()
}

/// The text of a tool result, with the call asserted to have succeeded at the protocol level.
fn text(reply: &Value) -> &str {
    assert!(
        reply["error"].is_null(),
        "the call failed as a protocol error: {reply}"
    );
    reply["result"]["content"][0]["text"]
        .as_str()
        .expect("one text content entry")
}

/// The plan's first end-to-end check: the thing the CLI cannot do today. `cddl check-cbor` prints
/// `mismatch at Report: expected map matching schema, got map of 3 keys` and stops; this must give
/// the byte offset of the value that broke it and say how much to trust the verdict.
#[test]
fn cddl_check_gives_a_byte_offset_and_states_its_own_semantics() {
    let (status, stdout, _) = session(
        "check",
        &[],
        &[
            INITIALIZE,
            &call(
                3,
                "cddl_check",
                serde_json::json!({
                    "schema_path": example("trace_demo.cddl"),
                    "cbor_path": example("trace_demo_bad.cbor"),
                }),
            ),
        ],
    );
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    let out = text(&replies[1]);

    // A document that does not match is an answer, not an error.
    assert_eq!(replies[1]["result"]["isError"], false, "{out}");
    assert!(out.starts_with("valid: no"), "{out}");
    assert!(out.contains("start rule: Report"), "{out}");
    assert!(
        out.contains("cbor 47..51"),
        "the offset the CLI cannot give: {out}"
    );
    assert!(out.contains("in rule uint"), "{out}");
    assert!(out.contains("ONE_PASS"), "the engine's reading: {out}");
    assert!(
        out.contains("known divergences from RFC 8610"),
        "a pass is only as strong as the divergences: {out}"
    );
}

/// The plan's second end-to-end check: 196 KB of CBOR, around 145,000 tokens of diagnostic
/// notation, and the reply must be small and must say what it left out.
#[test]
fn cbor_inspect_bounds_the_huge_example_and_says_what_it_elided() {
    let (status, stdout, _) = session(
        "inspect",
        &[],
        &[
            INITIALIZE,
            &call(
                3,
                "cbor_inspect",
                serde_json::json!({ "path": example("large_uint_array.cbor") }),
            ),
        ],
    );
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    let out = text(&replies[1]);

    assert!(
        out.len() < 8 * 1024,
        "{} bytes of reply for a bounded tool",
        out.len()
    );
    assert!(out.contains("578716 bytes EDN"), "{out}");
    assert!(out.contains("children elided"), "{out}");
    assert!(
        out.contains("at_offset"),
        "it must say how to see more: {out}"
    );
}

/// The corpus tool must find a real construction, name the document it came from, and carry the
/// attribution the corpus `README.md` asks for.
#[test]
fn cddl_corpus_search_finds_a_construction_with_its_source() {
    let (status, stdout, _) = session(
        "corpus",
        &[],
        &[
            INITIALIZE,
            &call(
                3,
                "cddl_corpus_search",
                serde_json::json!({ "query": ".cbor", "limit": 3 }),
            ),
        ],
    );
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    let out = text(&replies[1]);

    assert!(out.contains("blocks match"), "{out}");
    assert!(
        out.contains(".cddl ["),
        "a block with its tier and method: {out}"
    );
    assert!(out.contains("rfc-editor.org/rfc/"), "a citable URL: {out}");
    assert!(out.contains("IETF"), "attribution is required: {out}");
    assert!(
        !out.contains("all.cddl"),
        "the concatenation duplicates the blocks: {out}"
    );
}

/// Sign and verify over the protocol, against a key the agent owns and never sees.
///
/// The key is minted by `cbor-mcp key generate` rather than through `tps_cbor_core`, which is the
/// whole route an operator takes: the command line writes the store and the server reads it, and
/// a disagreement between the two about where the store is or what is in it would be invisible to
/// either half's own tests.
#[test]
fn cose_sign_then_verify_round_trips_without_exposing_the_key() {
    use tps_cbor_core::keystore::KeyStore;

    let dir = scratch("roundtrip").join("agent-keys");
    let (status, out, err) = cli(
        "roundtrip",
        &["key", "generate", "--alias", "es256", "--force"],
    );
    assert_eq!(status, 0, "{out}{err}");
    assert!(out.contains("ES256"), "{out}");
    let store = KeyStore::open(&dir).expect("the store the command just wrote");
    assert!(store.contains("es256"), "the server and the CLI disagree");

    let (status, stdout, _) = session(
        "roundtrip",
        &[],
        &[
            INITIALIZE,
            &call(
                3,
                "cose_sign",
                serde_json::json!({ "payload_text": "attested", "key": "es256" }),
            ),
        ],
    );
    assert_eq!(status, 0);
    let signed = text(&messages(&stdout)[1]).to_owned();
    assert!(signed.contains("COSE_Sign1"), "{signed}");
    assert!(signed.contains("ES256"), "{signed}");

    let path = signed
        .lines()
        .find_map(|line| line.strip_prefix("written to "))
        .expect("a path to the artefact")
        .to_owned();

    let (status, stdout, _) = session(
        "roundtrip",
        &[],
        &[
            INITIALIZE,
            &call(
                4,
                "cose_verify",
                serde_json::json!({ "path": path.clone() }),
            ),
        ],
    );
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    let verified = text(&replies[1]);
    assert!(verified.starts_with("verified: yes"), "{verified}");
    assert!(
        verified.contains("es256"),
        "the alias that matched: {verified}"
    );

    // The whole reason these two are tools rather than CLI calls: the private half stays in the
    // store. Checked against the stored bytes, so this is about the key and not about a likeness.
    let key_bytes = store.load("es256").expect("the key is there");
    let private_hex = tps_cbor_core::convert::to_hex(&key_bytes).replace(' ', "");
    assert!(!signed.contains(&private_hex), "{signed}");
    assert!(!verified.contains(&private_hex), "{verified}");
}

/// A tool called with nothing must say what it needs. Neither answer may be "not implemented":
/// that was true at step 5 and a caller would retry forever on it.
#[test]
fn a_tool_call_with_no_arguments_says_what_it_needs() {
    for name in [
        "cbor_inspect",
        "cddl_check",
        "cddl_corpus_search",
        "cose_sign",
        "cose_verify",
    ] {
        let (_, stdout, _) = session(
            "bare",
            &[],
            &[INITIALIZE, &call(3, name, serde_json::json!({}))],
        );
        let replies = messages(&stdout);
        let reply = &replies[1];

        // Either a request error or a failed tool result is correct; both must explain themselves.
        let message = match reply["error"].as_object() {
            Some(error) => {
                assert_eq!(error["code"], -32602, "{name}: {reply}");
                error["message"].as_str().expect("a message")
            }
            None => {
                assert_eq!(reply["result"]["isError"], true, "{name}: {reply}");
                text(reply)
            }
        };
        assert!(!message.is_empty(), "{name} failed without saying why");
        assert!(
            !message.contains("not yet implemented"),
            "{name}: {message}"
        );
    }
}

/// The plan's third end-to-end check, and the crate's hardest rule: a non-allowlisted alias
/// appears in **no** serialised response.
///
/// Asserted over the whole stdout stream rather than per reply, because the rule is about what
/// crosses the boundary and not about where in a message it crossed. Every route to the user store
/// is tried: the alias as `key`, the alias as a path, a listing-shaped request, and a trial verify
/// with no `key` at all -- which is the one that would leak by accident, since
/// `artefact::identify` iterates a whole store and reports the alias that matched.
#[test]
fn a_non_allowlisted_alias_appears_in_no_response() {
    use tps_cbor_core::cose::keygen::GenKeyKind;
    use tps_cbor_core::keystore::{KeyStore, Overwrite};

    // Neither alias may be a word that ordinary prose would use: the assertion is substring
    // absence over a whole stream, so an alias spelled `shared` passes or fails on sentences like
    // "no key the operator shared signed these bytes" rather than on a disclosure.
    const HIDDEN: &str = "customer-acme";
    const ALLOWED: &str = "k7x9";
    let dir = scratch("no-leak");
    let user_keys = dir.join("user-keys");
    let mut store = KeyStore::open(&user_keys).expect("a scratch user store");
    for alias in [HIDDEN, ALLOWED] {
        store
            .generate(alias, GenKeyKind::Ec2P256, "test", Overwrite::Replace)
            .expect("a key");
    }
    let hidden_file = user_keys.join(format!("{HIDDEN}.cbor"));

    let requests = [
        // Named outright, in the store that holds it.
        call(
            3,
            "cose_sign",
            serde_json::json!({ "payload_text": "x", "key": HIDDEN, "store": "user" }),
        ),
        // Named in the store that does not.
        call(
            4,
            "cose_sign",
            serde_json::json!({ "payload_text": "x", "key": HIDDEN }),
        ),
        // Reached for by filename, which is `<store>/<alias>.cbor` and therefore guessable.
        call(
            5,
            "cbor_inspect",
            serde_json::json!({ "path": hidden_file.display().to_string() }),
        ),
        // Trial verification over the user store: the reply names the alias that matched, so an
        // allowlist that leaked here would leak the rest of the store with it.
        call(
            6,
            "cose_verify",
            serde_json::json!({ "path": example("flat_tee_claims_signed.cbor"), "store": "user" }),
        ),
        // And with no store named at all, which is where a default of `user` would show up.
        call(
            7,
            "cose_verify",
            serde_json::json!({ "path": example("flat_tee_claims_signed.cbor") }),
        ),
    ];
    let lines: Vec<&str> = std::iter::once(INITIALIZE)
        .chain(requests.iter().map(String::as_str))
        .collect();

    let (status, stdout, stderr) = session(
        "no-leak",
        &[
            &format!("--user-keys=allow:{ALLOWED}"),
            "--user-keys-dir",
            &user_keys.display().to_string(),
        ],
        &lines,
    );
    assert_eq!(status, 0);
    let replies = messages(&stdout);
    assert_eq!(replies.len(), requests.len() + 1, "{stdout}");

    assert!(
        !stdout.contains(HIDDEN),
        "an alias the operator did not share crossed the protocol boundary: {stdout}"
    );
    // Not even the directory, whose own name is not a secret but whose listing is a short step
    // away from one.
    assert!(
        !stdout.contains(&user_keys.display().to_string()),
        "the user store's path crossed the boundary: {stdout}"
    );
    // The operator may see their own allowlist; the client may not.
    assert!(
        stderr.contains(&format!("1 allowed: {ALLOWED}")),
        "{stderr}"
    );
    assert!(!stdout.contains(ALLOWED), "{stdout}");
}

/// `key import` must refuse a file inside the user key store, over the real binary.
///
/// The unit test covers the refusal; this covers the wiring, which is the part that can regress
/// silently: `--user-keys-dir` is a `global = true` argument, and the check is against the
/// directory *in force*. If the flag stopped reaching the subcommand the refusal would still pass
/// its own test and the gate would be open for anyone who moved their store.
#[test]
fn key_import_refuses_a_file_inside_the_user_key_store() {
    use tps_cbor_core::cose::keygen::GenKeyKind;
    use tps_cbor_core::keystore::{KeyStore, Overwrite};

    let dir = scratch("import-gate");
    let user_keys = dir.join("user-keys");
    KeyStore::open(&user_keys)
        .expect("a scratch user store")
        .generate(
            "customer-acme",
            GenKeyKind::Ec2P256,
            "t",
            Overwrite::Replace,
        )
        .expect("a key");

    let file = user_keys.join("customer-acme.cbor");
    let (status, stdout, stderr) = cli(
        "import-gate",
        &[
            "key",
            "import",
            "--alias",
            "borrowed",
            "--key",
            &file.display().to_string(),
            "--json",
        ],
    );
    assert_eq!(status, 1, "{stdout}{stderr}");
    let value: Value = serde_json::from_str(stdout.trim()).expect("a JSON failure");
    let message = value["error"].as_str().expect("a message");
    assert!(message.contains("your own key store"), "{message}");

    let (status, listed, _) = cli("import-gate", &["key", "list", "--json"]);
    assert_eq!(status, 0);
    let value: Value = serde_json::from_str(listed.trim()).expect("one JSON object");
    assert_eq!(
        value["keys"].as_array().expect("an array").len(),
        0,
        "the key was imported anyway: {listed}"
    );
}

/// A bare `cbor-mcp` serves, and `cbor-mcp key …` does not. Both halves of that matter: every MCP
/// client configuration in existence invokes this binary with no subcommand, and a `key` command
/// that printed a protocol message would be read as one by a client that ran it by mistake.
#[test]
fn the_subcommand_is_optional_and_a_key_command_speaks_no_protocol() {
    let (status, stdout, stderr) = cli("key-only", &["key", "list"]);
    assert_eq!(status, 0, "{stderr}");
    assert!(
        stdout.starts_with("no keys in the agent key store"),
        "{stdout}"
    );
    assert!(
        serde_json::from_str::<Value>(stdout.lines().next().unwrap_or_default()).is_err(),
        "a key command answered in protocol shape: {stdout}"
    );
    assert!(
        !stderr.contains("cbor-mcp: user keys"),
        "the session banner belongs to a session: {stderr}"
    );

    // And the configuration every client already has still serves.
    let (status, stdout, _) = session("bare-serves", &[], &[INITIALIZE]);
    assert_eq!(status, 0);
    assert_eq!(
        messages(&stdout)[0]["result"]["serverInfo"]["name"],
        "cbor-mcp"
    );
}
