/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! JSON-RPC 2.0 over newline-delimited stdio, hand-rolled.
//!
//! Three properties are worth stating because they are what make 200 lines sufficient here, and
//! each of them would stop being true if the transport grew:
//!
//! 1. **One connection, sequential.** stdio gives exactly one peer and MCP's stdio transport
//!    sends one message per line. There is nothing to multiplex, so there is nothing to await.
//! 2. **stdout belongs to the protocol.** Nothing in this crate may write to stdout except
//!    [`serve`]. Diagnostics go to stderr.
//! 3. **A request always gets a reply; a notification never does.** The distinction is the
//!    presence of `id`, and getting it wrong wedges a client that is waiting -- or confuses one
//!    that is not.
//!
//! The alternative was `rmcp`, which is tokio-based. The root workspace has no async runtime at
//! all, and adding the first one would change the dependency character of every
//! `cargo build --workspace` and bring a large subtree under `cargo deny`.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

/// The MCP revisions this server will speak.
///
/// Ordered newest first; the first entry is what an unrecognised request gets told. A client that
/// asks for one of these is answered with the one it asked for, which is what the specification's
/// version negotiation requires: the server replies with the version it will *use*, not with its
/// own preference.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC 2.0 §5.1 error codes, plus nothing of our own.
///
/// Application-level failures -- a file that will not parse, a CBOR document that does not match
/// a schema -- are *not* these. They come back as a successful `tools/call` result carrying
/// `isError: true`, because the request was well formed and was answered. Reporting them as
/// protocol errors would tell a client its message was malformed when it was not.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
}

/// What a [`Handler`] produces for one request.
pub type Outcome = Result<Value, RpcError>;

/// A JSON-RPC error, as returned by a [`Handler`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            code::METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }

    fn to_json(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

/// The part of a server that decides what a method means.
///
/// Separated from the loop so that the loop can be tested against a handler that is not the real
/// one, and so that the real one is not written against `stdin`.
pub trait Handler {
    /// Answer `method`. `params` is `Value::Null` when the request carried none.
    fn call(&mut self, method: &str, params: &Value) -> Outcome;
}

/// Drive `handler` over newline-delimited JSON-RPC, reading from `input` and writing to `output`.
///
/// Returns when `input` reaches end of file, which is how an MCP client shuts a server down: it
/// closes the pipe. A read error is fatal and is returned; a *message* error never is, because
/// one unparseable line is not a reason to drop a session.
pub fn serve<R: BufRead, W: Write>(
    input: R,
    mut output: W,
    handler: &mut dyn Handler,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_line(&line, handler) {
            writeln!(output, "{response}")?;
            // A client is blocked on this reply, and stdout to a pipe is block-buffered, so
            // without this the session deadlocks at the first request rather than at some later
            // 8 KiB boundary.
            output.flush()?;
        }
    }
    Ok(())
}

/// Turn one line into one response, or into `None` for a notification.
///
/// Split out from [`serve`] because it is the whole of the protocol's decision-making and is
/// worth testing without a reader and a writer around it.
pub fn handle_line(line: &str, handler: &mut dyn Handler) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        // `id: null` because there is no id to echo: the message did not parse, so nothing in it
        // can be trusted, including its id. JSON-RPC 2.0 §5 requires null here.
        Err(e) => {
            return Some(error_response(
                Value::Null,
                code::PARSE_ERROR,
                e.to_string(),
            ));
        }
    };

    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            message.get("id").cloned().unwrap_or(Value::Null),
            code::INVALID_REQUEST,
            "a request must carry a string `method`",
        ));
    };

    // A notification has no `id` and must get no reply, even when it fails. `handler` is still
    // called: `notifications/initialized` is a notification and the handler may want to see it.
    let id = message.get("id").cloned();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let outcome = handler.call(method, &params);

    let id = id?;
    Some(match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e.to_json() }),
    })
}

fn error_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": RpcError::new(code, message).to_json(),
    })
}

/// The `initialize` result, given whatever the client asked for in `params`.
///
/// `server_name` and `server_version` are the caller's because this function is about the
/// protocol, not about this particular server.
pub fn initialize_result(params: &Value, server_name: &str, server_version: &str) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        SUPPORTED_PROTOCOL_VERSIONS[0]
    };

    json!({
        "protocolVersion": version,
        // Tools only. No prompts, no resources, no sampling: a capability declared and not
        // implemented is worse than one not declared, because a client will call it.
        "capabilities": { "tools": {} },
        "serverInfo": { "name": server_name, "version": server_version },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A handler that records what it was asked and answers predictably.
    struct Spy {
        seen: Vec<String>,
    }

    impl Handler for Spy {
        fn call(&mut self, method: &str, _params: &Value) -> Outcome {
            self.seen.push(method.to_owned());
            match method {
                "ping" => Ok(json!({})),
                "boom" => Err(RpcError::new(code::INTERNAL_ERROR, "boom")),
                other => Err(RpcError::method_not_found(other)),
            }
        }
    }

    fn spy() -> Spy {
        Spy { seen: Vec::new() }
    }

    #[test]
    fn a_request_is_answered_with_its_own_id() {
        let mut handler = spy();
        let response = handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#, &mut handler)
            .expect("a request gets a reply");
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"], json!({}));
        assert!(response.get("error").is_none());
    }

    /// Ids are echoed, not interpreted: the specification allows a string or a number, and a
    /// client that sent `"a"` and received `0` has no way to match the reply to its request.
    #[test]
    fn a_string_id_comes_back_as_a_string() {
        let mut handler = spy();
        let response = handle_line(
            r#"{"jsonrpc":"2.0","id":"a-1","method":"ping"}"#,
            &mut handler,
        )
        .expect("a reply");
        assert_eq!(response["id"], "a-1");
    }

    /// The one that wedges a client if it is wrong in either direction: a reply to a notification
    /// is an unmatched message, and a missing reply to a request is a hang.
    #[test]
    fn a_notification_is_delivered_and_gets_no_reply() {
        let mut handler = spy();
        assert!(
            handle_line(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &mut handler
            )
            .is_none()
        );
        assert_eq!(handler.seen, ["notifications/initialized"]);

        // Even when the handler rejects it.
        assert!(handle_line(r#"{"jsonrpc":"2.0","method":"boom"}"#, &mut handler).is_none());
    }

    #[test]
    fn a_handler_failure_becomes_an_error_object_not_a_result() {
        let mut handler = spy();
        let response = handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"boom"}"#, &mut handler)
            .expect("a reply");
        assert_eq!(response["error"]["code"], code::INTERNAL_ERROR);
        assert_eq!(response["error"]["message"], "boom");
        assert!(response.get("result").is_none());
    }

    #[test]
    fn an_unknown_method_is_minus_32601() {
        let mut handler = spy();
        let response = handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#, &mut handler)
            .expect("a reply");
        assert_eq!(response["error"]["code"], code::METHOD_NOT_FOUND);
    }

    /// A malformed line is answered with `id: null`, because the id cannot be recovered from a
    /// message that did not parse, and is not fatal: the next line is still read.
    #[test]
    fn a_malformed_line_is_answered_and_the_session_continues() {
        let mut handler = spy();
        let response = handle_line("{not json", &mut handler).expect("a reply");
        assert_eq!(response["error"]["code"], code::PARSE_ERROR);
        assert_eq!(response["id"], Value::Null);
        assert!(handler.seen.is_empty(), "the handler never saw it");

        let input = "{not json\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n";
        let mut out = Vec::new();
        serve(input.as_bytes(), &mut out, &mut handler).expect("the loop survives");
        let text = String::from_utf8(out).expect("UTF-8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one reply per message: {text}");
        assert!(lines[1].contains("\"id\":2"));
    }

    #[test]
    fn a_message_without_a_method_is_minus_32600() {
        let mut handler = spy();
        let response = handle_line(r#"{"jsonrpc":"2.0","id":1}"#, &mut handler).expect("a reply");
        assert_eq!(response["error"]["code"], code::INVALID_REQUEST);
        assert_eq!(
            response["id"], 1,
            "the id is still echoed where there is one"
        );
    }

    #[test]
    fn blank_lines_are_skipped_rather_than_answered() {
        let mut handler = spy();
        let mut out = Vec::new();
        serve("\n   \n".as_bytes(), &mut out, &mut handler).expect("ok");
        assert!(out.is_empty());
    }

    /// One response per line, with no embedded newline, which is what makes the framing work.
    #[test]
    fn each_response_is_exactly_one_line() {
        let mut handler = spy();
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"boom\"}\n";
        let mut out = Vec::new();
        serve(input.as_bytes(), &mut out, &mut handler).expect("ok");
        let text = String::from_utf8(out).expect("UTF-8");
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn a_known_protocol_version_is_echoed_and_an_unknown_one_is_not() {
        for version in SUPPORTED_PROTOCOL_VERSIONS {
            let result = initialize_result(&json!({"protocolVersion": version}), "n", "v");
            assert_eq!(result["protocolVersion"], version);
        }

        let result = initialize_result(&json!({"protocolVersion": "1999-01-01"}), "n", "v");
        assert_eq!(result["protocolVersion"], SUPPORTED_PROTOCOL_VERSIONS[0]);
        assert_eq!(result["serverInfo"]["name"], "n");
        assert_eq!(result["serverInfo"]["version"], "v");
        assert!(result["capabilities"]["tools"].is_object());
        assert!(
            result["capabilities"].get("prompts").is_none(),
            "a capability declared and not implemented will be called"
        );
    }
}
