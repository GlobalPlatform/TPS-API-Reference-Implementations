/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! What a tool body returns, and the two very different ways one can fail.
//!
//! # Why a failure is not an error
//!
//! A file that will not open, CBOR that does not match a schema, a signature that does not
//! verify: each of those is an *answer*. The request was well formed and the server answered it.
//! They come back as a successful `tools/call` carrying `isError: true`, which is what MCP's
//! tool-result shape is for, and which a model can read and act on.
//!
//! A JSON-RPC error (`-327xx`) says something different: the message itself was wrong. A client
//! that receives one for "your CBOR does not match" learns that its *protocol* is broken, which
//! it is not, and some clients abandon a session over it. [`ToolError`] keeps the two apart at
//! the type level so that a tool body cannot accidentally report one as the other.
//!
//! # Why every reply is text
//!
//! One `content` entry, of type `text`, and nothing in `structuredContent`. MCP allows both, and
//! a client may splice either into the model's context -- or both. Sending the same information
//! twice would double the cost of exactly the tool set that exists to reduce it, and JSON framing
//! runs 30-40% over the same facts written as lines. So: lines.

use serde_json::{Value, json};

use crate::rpc::RpcError;

/// The hard ceiling on one reply's text, as a backstop.
///
/// Each tool bounds its own output, and this is not how that happens -- it is what catches the
/// case a tool's own bound missed. 64 KiB is roughly 16,000 tokens: far too much to be an
/// acceptable answer, which is the point. Reaching it is a defect, not a configuration.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;

/// What a tool narrows its own output to fit.
///
/// 8 KiB, around 2,000 tokens: large enough for a realistic claims map or a page of corpus
/// excerpts, small enough that a handful of calls does not displace the conversation that prompted
/// them. Unlike [`MAX_REPLY_BYTES`] this is not a backstop but a *target*: a tool that overshoots
/// it narrows its budget and says what it narrowed, because an answer the caller can act on beats
/// a complete one it cannot afford.
pub const SOFT_REPLY_BYTES: usize = 8 * 1024;

/// How a tool body failed.
#[derive(Debug)]
pub enum ToolError {
    /// The request was malformed: a missing argument, a wrong type, two operands where one was
    /// wanted. Becomes a JSON-RPC error, because the client's message is what is wrong.
    Request(RpcError),
    /// The request was fine and the answer is a failure. Becomes `isError: true`.
    Failed(String),
}

impl From<RpcError> for ToolError {
    fn from(error: RpcError) -> Self {
        Self::Request(error)
    }
}

/// A tool body's result: the reply text, or one of the two failures.
pub type ToolOutcome = Result<String, ToolError>;

/// Fail with a message the caller is meant to read and act on.
///
/// Generic in the success type so it can be returned from anywhere in a body, including from a
/// helper whose success type is not a `String`.
pub fn failed<T>(message: impl Into<String>) -> Result<T, ToolError> {
    Err(ToolError::Failed(message.into()))
}

/// A successful `tools/call` result.
pub fn content(text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": bounded(text) }],
        "isError": false,
    })
}

/// A `tools/call` result reporting that the operation did not succeed.
pub fn error_content(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": bounded(message) }],
        "isError": true,
    })
}

/// `text`, truncated to [`MAX_REPLY_BYTES`] on a character boundary and told so.
fn bounded(text: &str) -> String {
    if text.len() <= MAX_REPLY_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_REPLY_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n... reply truncated at {} of {} bytes; this is a defect in the tool's own bounding, \
         so narrow the request (lower depth, lower limit) and report it.\n",
        &text[..end],
        end,
        text.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::code;

    #[test]
    fn a_result_carries_one_text_entry_and_says_whether_it_failed() {
        let ok = content("two lines\nof answer");
        assert_eq!(ok["isError"], false);
        let entries = ok["content"].as_array().expect("an array");
        assert_eq!(entries.len(), 1, "never the same answer twice");
        assert_eq!(entries[0]["type"], "text");
        assert_eq!(entries[0]["text"], "two lines\nof answer");
        assert!(
            ok.get("structuredContent").is_none(),
            "a second copy doubles the cost of the thing that exists to reduce it"
        );

        let bad = error_content("no such file");
        assert_eq!(bad["isError"], true);
        assert_eq!(bad["content"][0]["text"], "no such file");
    }

    /// The distinction the type exists for: a schema mismatch is an answer, a missing argument is
    /// a broken message, and a client treats the two completely differently.
    #[test]
    fn a_failure_and_a_request_error_are_different_things() {
        let failure: ToolError = failed::<()>("does not match").expect_err("a failure");
        assert!(matches!(failure, ToolError::Failed(_)));

        let request: ToolError = RpcError::invalid_params("`query` is required").into();
        match request {
            ToolError::Request(e) => assert_eq!(e.code, code::INVALID_PARAMS),
            ToolError::Failed(m) => panic!("a bad argument became an answer: {m}"),
        }
    }

    #[test]
    fn an_oversized_reply_is_cut_on_a_character_boundary_and_admits_it() {
        // Multi-byte, so a naive slice would panic rather than truncate.
        let huge = "é".repeat(MAX_REPLY_BYTES);
        let result = content(&huge);
        let text = result["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("reply truncated"), "it must say so");
        assert!(text.len() < huge.len());

        let exact = "a".repeat(MAX_REPLY_BYTES);
        assert_eq!(
            content(&exact)["content"][0]["text"],
            exact,
            "the limit itself is not over it"
        );
    }
}
