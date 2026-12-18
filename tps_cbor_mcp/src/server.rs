/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The MCP method set: what `initialize`, `tools/list` and `tools/call` mean here.

use serde_json::{Value, json};

use crate::config::Config;
use crate::reply::{ToolError, content, error_content};
use crate::rpc::{Handler, Outcome, RpcError, initialize_result};
use crate::{check, corpus, inspect, sign, tools};

/// The server's name and version as reported in `initialize`.
///
/// The name is the binary's, not the crate's, because that is what an operator typed into their
/// client configuration and what they will search for when something goes wrong.
pub const SERVER_NAME: &str = "cbor-mcp";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// One session's state.
pub struct Server {
    config: Config,
    initialized: bool,
}

impl Server {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            initialized: false,
        }
    }

    /// The policy in force, which no request can widen.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Whether the client has completed the handshake.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Dispatch one `tools/call`.
    ///
    /// The three-way split in the return is the whole point of [`ToolError`]: a tool that answers
    /// and a tool that answers *badly* are both a successful call, and only a malformed request is
    /// a JSON-RPC error. See `reply.rs` for why conflating them breaks clients.
    fn call_tool(&mut self, params: &Value) -> Outcome {
        let name = tools::require_str(params, "name")?;
        if !tools::TOOL_NAMES.contains(&name) {
            // `-32602`, not `-32601`: `tools/call` exists and was dispatched. The *argument* was
            // wrong, and a client that sees "method not found" will conclude the server does not
            // speak MCP rather than that it asked for a tool that is not there.
            return Err(RpcError::invalid_params(format!("no such tool: {name}")));
        }

        // Absent `arguments` is an empty object rather than an error: a tool whose every argument
        // is optional is legitimately called with none, and the bodies report what they need.
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let outcome = match name {
            "cbor_inspect" => inspect::run(&self.config, &arguments),
            "cddl_check" => check::run(&self.config, &arguments),
            "cddl_corpus_search" => corpus::run(&self.config, &arguments),
            "cose_sign" => sign::sign(&self.config, &arguments),
            "cose_verify" => sign::verify(&self.config, &arguments),
            other => unreachable!("{other} is in TOOL_NAMES but has no body"),
        };

        match outcome {
            Ok(text) => Ok(content(&text)),
            Err(ToolError::Failed(message)) => Ok(error_content(&message)),
            Err(ToolError::Request(error)) => Err(error),
        }
    }
}

impl Handler for Server {
    fn call(&mut self, method: &str, params: &Value) -> Outcome {
        match method {
            "initialize" => {
                self.initialized = true;
                Ok(initialize_result(params, SERVER_NAME, SERVER_VERSION))
            }
            // A notification, so whatever this returns is discarded. Accepted rather than
            // rejected because a client that is told its handshake failed may abandon the
            // session.
            "notifications/initialized" => Ok(Value::Null),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools::list()),
            "tools/call" => self.call_tool(params),
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::UserKeyPolicy;
    use crate::rpc::{code, handle_line};

    fn server() -> Server {
        Server::new(
            Config::resolve(
                Some(PathBuf::from("/tmp/cbor-mcp-test/agent")),
                UserKeyPolicy::Hidden,
                Some(PathBuf::from("/tmp/cbor-mcp-test/out")),
            )
            .expect("explicit directories always resolve"),
        )
    }

    #[test]
    fn initialize_reports_this_binary_and_its_version() {
        let mut server = server();
        assert!(!server.is_initialized());
        let result = server
            .call("initialize", &json!({"protocolVersion": "2025-06-18"}))
            .expect("initialize succeeds");
        assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(result["serverInfo"]["version"], SERVER_VERSION);
        assert!(server.is_initialized());
    }

    /// `tools/list` before `initialize` is answered rather than refused. The specification has
    /// the client initialize first, but refusing would turn a client's ordering quirk into a
    /// dead session for no gain: listing tools discloses nothing.
    #[test]
    fn tools_list_returns_the_five_tools_whatever_the_handshake_state() {
        let mut server = server();
        for _ in 0..2 {
            let result = server.call("tools/list", &Value::Null).expect("a list");
            let listed = result["tools"].as_array().expect("an array");
            assert_eq!(listed.len(), 5);
            server
                .call("initialize", &json!({}))
                .expect("initialize succeeds");
        }
    }

    /// Every declared tool has a body, and a call with no arguments reaches it: the reply is a
    /// tool result saying what was missing, not a JSON-RPC error and not an unimplemented one.
    #[test]
    fn every_declared_tool_is_dispatched_and_answers_for_itself() {
        let mut server = server();
        for name in tools::TOOL_NAMES {
            match server.call("tools/call", &json!({"name": name, "arguments": {}})) {
                Ok(result) => {
                    assert_eq!(
                        result["isError"], true,
                        "{name} succeeded with no arguments at all"
                    );
                    let text = result["content"][0]["text"].as_str().unwrap_or_default();
                    assert!(!text.is_empty(), "{name} failed without saying why");
                }
                // `cbor_inspect` and the rest resolve their operand first, and a missing operand
                // is a malformed request rather than a failure. Either answer is correct here;
                // "not implemented" is not.
                Err(error) => {
                    assert_eq!(error.code, code::INVALID_PARAMS, "{name}");
                    assert!(
                        !error.message.contains("not yet implemented"),
                        "{name}: {}",
                        error.message
                    );
                }
            }
        }
    }

    /// A tool that answers "this does not match" has succeeded. Reporting it as `-32xxx` tells a
    /// client its protocol is broken, and some abandon the session over it.
    #[test]
    fn a_negative_answer_is_a_successful_call_carrying_is_error() {
        let mut server = server();
        let schema = format!("{}/../examples/trace_demo.cddl", env!("CARGO_MANIFEST_DIR"));
        let cbor = format!(
            "{}/../examples/trace_demo_bad.cbor",
            env!("CARGO_MANIFEST_DIR")
        );
        let result = server
            .call(
                "tools/call",
                &json!({
                    "name": "cddl_check",
                    "arguments": { "schema_path": schema, "cbor_path": cbor },
                }),
            )
            .expect("a check that runs is a successful call");
        assert_eq!(
            result["isError"], false,
            "a document that does not match is still an answer"
        );
        let text = result["content"][0]["text"].as_str().expect("text");
        assert!(text.starts_with("valid: no"), "{text}");
    }

    /// An unknown *tool* is a bad argument to a method that exists, which is a different thing
    /// from an unknown method.
    #[test]
    fn an_unknown_tool_is_a_parameter_error_and_an_unknown_method_is_not() {
        let mut server = server();
        let error = server
            .call("tools/call", &json!({"name": "rm_rf"}))
            .expect_err("no such tool");
        assert_eq!(error.code, code::INVALID_PARAMS);
        assert!(error.message.contains("rm_rf"));

        let error = server
            .call("tools/call", &json!({}))
            .expect_err("no name at all");
        assert_eq!(error.code, code::INVALID_PARAMS);

        let error = server
            .call("resources/list", &Value::Null)
            .expect_err("not a capability we declared");
        assert_eq!(error.code, code::METHOD_NOT_FOUND);
    }

    /// The handshake notification must be accepted silently. A reply to it is an unmatched
    /// message at the client; an error to it may abort the session.
    #[test]
    fn the_initialized_notification_is_accepted_and_unanswered() {
        let mut server = server();
        assert!(
            handle_line(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &mut server
            )
            .is_none()
        );
    }

    #[test]
    fn the_launch_policy_is_what_the_server_holds() {
        let server = server();
        assert_eq!(server.config().user_keys, UserKeyPolicy::Hidden);
        assert!(server.config().agent_keys.ends_with("agent"));
    }
}
