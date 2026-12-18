/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The `--json` envelope: one line on stdout, whether the run succeeded or failed.
//!
//! Four of this tool's five commands write a *document* to stdout -- a COSE message, a recovered
//! payload, a plaintext -- so there is nowhere in the default output to put a size, a path or a
//! failure. `--json` moves the document inside an envelope and leaves stderr empty, so a caller
//! reads one line from one stream whatever happened.
//!
//! Two fields answer two different questions, following `cddl check-cbor --json`:
//!
//! * `ok` -- whether the run reached a verdict at all. `false` carries an `error` object and no
//!   verdict.
//! * `valid` -- the verdict, on the two commands that have one. A COSE_Sign1 that does not
//!   verify is not a failure of the tool: it is the answer, and `ok: false` would say the
//!   question went unanswered. Exit codes are unchanged, so both still exit 1.

use std::path::Path;

use serde_json::{Value, json};

use crate::error::CliError;
use crate::io::write_output;

/// Write `value` to stdout as one line.
pub fn emit(value: Value) {
    println!("{value}");
}

/// `path` as JSON, or `null` for the stdin/stdout default.
pub fn path_json(path: Option<&Path>) -> Value {
    match path {
        Some(p) => Value::from(p.display().to_string()),
        None => Value::Null,
    }
}

/// `data` as hex, or `null` where there is none.
///
/// For the optional byte strings a COSE header carries -- a `kid` above all -- where the absence
/// is as informative as the value. `ops::sign` writes no `kid`, so a response reporting `null`
/// here is reporting something true about how the artifact was made.
pub fn hex_json(data: Option<&[u8]>) -> Value {
    match data {
        Some(bytes) => Value::from(hex::encode(bytes)),
        None => Value::Null,
    }
}

/// Deliver `data` to `output` if one was given, and return what the envelope should say about it.
///
/// The hex when the bytes have nowhere else to go, `null` when they went to the file. Under
/// `--json` stdout is the envelope, so the raw binary that [`write_output`] would otherwise put
/// there has to become either a file or a field -- and hex is the field a caller can use without
/// a second tool. `-o` is therefore also how a caller keeps a payload out of its own transcript.
pub fn deliver(output: Option<&Path>, data: &[u8]) -> Result<Value, CliError> {
    match output {
        Some(path) => {
            write_output(Some(path), data)?;
            Ok(Value::Null)
        }
        None => Ok(Value::from(hex::encode(data))),
    }
}

/// The envelope for a failure, named by the command that failed.
pub fn failure(command: &str, error: &CliError) -> Value {
    json!({
        "command": command,
        "ok": false,
        "error": { "kind": error.kind(), "message": error.to_string() },
    })
}
