/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Turning a declared operand into bytes or text.
//!
//! [`crate::tools::resolve`] decides *which* of `path`, `hex`, `edn` or `text` a request used.
//! This module is what happens next: reading, hex-decoding or EDN-decoding it, with a size cap
//! and one refusal.
//!
//! # The size cap
//!
//! Every reply is bounded, but the *input* is not the reply, and two operations here are O(input)
//! in memory: `SpanMap::build` renders a whole document to a `String` before anything is elided,
//! and EDN runs close to twice the size of the CBOR it describes. [`MAX_INPUT_BYTES`] is what
//! keeps a mistyped path from turning into a multi-gigabyte allocation inside a server the
//! operator cannot see.
//!
//! # The refusal
//!
//! A `path` under the operator's own key store is refused. Without that, `--user-keys` would gate
//! aliases while leaving every key readable by anyone who knows the filename, which is a gate in
//! name only. It is not a sandbox -- an agent with Read or Bash reaches those files anyway, and
//! `README.md` says so -- but it does mean no tool here is the thing that discloses one.

use std::path::Path;

use tps_cbor_core::convert;

use crate::config::Config;
use crate::reply::{ToolError, failed};
use crate::tools::{Source, SourceKind};

/// The largest operand this server will read.
///
/// 8 MiB. Chosen against what the operations behind it cost rather than against what a filesystem
/// can hold: at this size a CBOR document is around 16 MiB of diagnostic notation and the span
/// table over it is larger again, which is already far past anything a developer inspects by
/// hand.
pub const MAX_INPUT_BYTES: u64 = 8 * 1024 * 1024;

/// Read `source` as a CBOR document, from whichever form it arrived in.
pub fn cbor(config: &Config, source: Source<'_>) -> Result<Vec<u8>, ToolError> {
    match source.kind {
        SourceKind::Path => read_file(config, source.value),
        SourceKind::Hex => hex(source.value, "CBOR"),
        SourceKind::Edn => convert::edn_to_cbor(source.value)
            .map_err(|e| ToolError::Failed(format!("the edn does not decode: {e}"))),
        // Not reachable through any declared schema: no tool offers `text` for a CBOR operand.
        // Stated rather than left to a panic, because the schemas and this match are edited
        // independently.
        SourceKind::Text => failed("a CBOR operand cannot be given as plain text; use hex or edn"),
    }
}

/// Read `source` as text, for an operand that is text to begin with -- a CDDL schema.
pub fn text(config: &Config, source: Source<'_>) -> Result<String, ToolError> {
    match source.kind {
        SourceKind::Path => {
            let bytes = read_file(config, source.value)?;
            String::from_utf8(bytes)
                .map_err(|e| ToolError::Failed(format!("{} is not UTF-8 text: {e}", source.value)))
        }
        SourceKind::Text => Ok(source.value.to_owned()),
        SourceKind::Hex | SourceKind::Edn => {
            failed("a text operand takes a path or the text itself")
        }
    }
}

/// Read `source` as arbitrary bytes, for a payload whose shape is the caller's business.
pub fn bytes(config: &Config, source: Source<'_>) -> Result<Vec<u8>, ToolError> {
    match source.kind {
        SourceKind::Path => read_file(config, source.value),
        SourceKind::Hex => hex(source.value, "payload"),
        // Deliberately the bytes of the string as written, with no trailing newline added: a
        // signature covers exactly what it covers, and a payload the server quietly altered would
        // verify against bytes the caller never sent.
        SourceKind::Text => Ok(source.value.as_bytes().to_vec()),
        SourceKind::Edn => convert::edn_to_cbor(source.value)
            .map_err(|e| ToolError::Failed(format!("the edn does not decode: {e}"))),
    }
}

/// Decode a hex string, naming `what` it was meant to be.
///
/// Public because two arguments arrive as hex without being operands: `cose_sign`'s and
/// `cose_verify`'s `aad`.
pub fn hex(value: &str, what: &str) -> Result<Vec<u8>, ToolError> {
    convert::from_hex(value).map_err(|e| ToolError::Failed(format!("the {what} hex is bad: {e}")))
}

/// Read a file, refusing the key store and anything over [`MAX_INPUT_BYTES`].
fn read_file(config: &Config, path: &str) -> Result<Vec<u8>, ToolError> {
    let path = Path::new(path);

    if config.is_under_user_keys(path) {
        // The path came from the caller, so echoing nothing about it discloses nothing: what must
        // not happen is this server reading the file and putting its contents in a transcript.
        return failed(
            "that path is inside your own key store, which this server does not read. Keys the \
             operator has shared are reachable by alias with `store: \"user\"`.",
        );
    }

    let metadata = std::fs::metadata(path)
        .map_err(|e| ToolError::Failed(format!("cannot read {}: {e}", path.display())))?;
    if metadata.is_dir() {
        return failed(format!("{} is a directory", path.display()));
    }
    if metadata.len() > MAX_INPUT_BYTES {
        return failed(format!(
            "{} is {} bytes; this server reads at most {MAX_INPUT_BYTES}",
            path.display(),
            metadata.len()
        ));
    }

    std::fs::read(path)
        .map_err(|e| ToolError::Failed(format!("cannot read {}: {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::UserKeyPolicy;

    fn source(kind: SourceKind, value: &str) -> Source<'_> {
        Source { kind, value }
    }

    /// A configuration with explicit directories, so nothing here touches the real ones.
    fn config() -> Config {
        Config::resolve(
            Some(PathBuf::from("/tmp/cbor-mcp-source-test/agent")),
            UserKeyPolicy::Hidden,
            Some(PathBuf::from("/tmp/cbor-mcp-source-test/out")),
        )
        .expect("explicit directories always resolve")
    }

    #[test]
    fn the_three_cbor_forms_all_reach_the_same_bytes() {
        let config = config();
        let from_hex = cbor(&config, source(SourceKind::Hex, "a1616103")).expect("hex decodes");
        let from_edn = cbor(&config, source(SourceKind::Edn, r#"{"a": 3}"#)).expect("edn decodes");
        assert_eq!(from_hex, from_edn);
        assert_eq!(from_hex, vec![0xa1, 0x61, 0x61, 0x03]);
    }

    /// Each of these is a failure rather than a protocol error: the caller asked a well formed
    /// question and the answer is that the operand is not usable.
    #[test]
    fn an_unusable_operand_is_a_failure_and_says_what_is_wrong() {
        let config = config();
        for (kind, value, expected) in [
            (SourceKind::Hex, "zz", "hex is bad"),
            (SourceKind::Edn, "{oops", "does not decode"),
            (SourceKind::Text, "a = int", "cannot be given as plain text"),
            (SourceKind::Path, "/nonexistent/x.cbor", "cannot read"),
        ] {
            match cbor(&config, source(kind, value)) {
                Err(ToolError::Failed(message)) => assert!(
                    message.contains(expected),
                    "{kind:?} {value:?}: {message:?} does not mention {expected:?}"
                ),
                Err(ToolError::Request(e)) => panic!("{kind:?} became a protocol error: {e:?}"),
                Ok(_) => panic!("{kind:?} {value:?} was accepted"),
            }
        }
    }

    #[test]
    fn a_text_operand_takes_a_path_or_the_text_itself() {
        let config = config();
        assert_eq!(
            text(&config, source(SourceKind::Text, "a = int")).expect("inline"),
            "a = int"
        );
        assert!(text(&config, source(SourceKind::Hex, "a1")).is_err());

        let schema = concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/trace_demo.cddl");
        let read = text(&config, source(SourceKind::Path, schema)).expect("the example schema");
        assert!(
            read.contains('='),
            "a schema has at least one rule: {read:?}"
        );
    }

    /// A payload is bytes, not a document: the server must not reinterpret it.
    #[test]
    fn a_text_payload_is_signed_exactly_as_written() {
        let config = config();
        assert_eq!(
            bytes(&config, source(SourceKind::Text, "hello")).expect("text"),
            b"hello".to_vec()
        );
        assert_eq!(
            bytes(&config, source(SourceKind::Hex, "00ff")).expect("hex"),
            vec![0x00, 0xff]
        );
    }

    #[test]
    fn a_directory_is_refused_rather_than_read() {
        let error = cbor(
            &config(),
            source(SourceKind::Path, env!("CARGO_MANIFEST_DIR")),
        )
        .expect_err("a directory is not a document");
        match error {
            ToolError::Failed(message) => assert!(message.contains("is a directory"), "{message}"),
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// The gate is about aliases, and it would be worth nothing if a filename got round it.
    #[test]
    fn a_path_inside_the_user_key_store_is_refused() {
        let config = config().with_user_keys_dir(Some(PathBuf::from("/srv/elsewhere/keys")));
        let error = cbor(
            &config,
            source(SourceKind::Path, "/srv/elsewhere/keys/anything.cbor"),
        )
        .expect_err("the key store is not readable by path");
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("key store"), "{message}");
                assert!(
                    !message.contains("cannot read"),
                    "refused for being in the store, not for being absent: {message}"
                );
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }
}
