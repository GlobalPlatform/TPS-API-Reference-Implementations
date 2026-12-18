/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `edn-tool` — convert between CBOR diagnostic notation (EDN) and binary CBOR.
//!
//! # Usage
//!
//! ```text
//! edn-tool encode [<file>]   # EDN text  → binary CBOR on stdout
//! edn-tool decode [<file>]   # binary CBOR → EDN text on stdout
//! ```
//!
//! `<file>` defaults to stdin when omitted.  Use `--output` to write to a file
//! instead of stdout.
//!
//! # Machine-readable output
//!
//! Without `--json` this tool's stdout *is* the converted document. That is what makes it
//! composable in a shell pipeline, and it is also what makes it unaddressable to a caller that
//! wants to know something *about* the conversion: there is nowhere to put a size, a path or a
//! failure without corrupting the payload. `--json` moves the payload inside a one-line envelope
//! on stdout and leaves stderr empty, so a caller reads one line from one stream whatever
//! happened.
//!
//! The envelope reports the document's size in both forms, which is the part worth having.
//! `examples/large_uint_array.cbor` is 196,333 bytes of CBOR and 382,107 bytes of EDN, roughly
//! 95,000 tokens; the repository's signed-claims example is 349 and 698. Nothing about a CBOR
//! file says which of those two orders of magnitude a caller is about to render, and today the
//! only way to find out is to render it. With `-o` the payload goes to the file and the envelope
//! carries the two sizes alone.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use tps_minicbor::{Decoder, DiagnosticError, EdnError, parse_edn};

// ─── CLI ─────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "edn-tool",
    version,
    about = "Convert between CBOR diagnostic notation (EDN) and binary CBOR (RFC 8949 §8)"
)]
struct Cli {
    /// Report one line of JSON on stdout instead of the converted document
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Encode EDN text to binary CBOR
    Encode {
        /// EDN input file (default: stdin)
        file: Option<PathBuf>,

        /// Write binary CBOR to this file instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Decode binary CBOR to EDN text
    Decode {
        /// Binary CBOR input file (default: stdin)
        file: Option<PathBuf>,

        /// Write EDN text to this file instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
}

/// The subcommand names, as they are written on the command line.
const ENCODE: &str = "encode";
const DECODE: &str = "decode";

impl Command {
    /// This subcommand's name.
    ///
    /// Carried as the envelope's `command` field so that a response found on its own -- in a log,
    /// a transcript, a bug report -- says what produced it. The two directions have different
    /// fields, and without this a reader has to infer which one it is holding.
    fn name(&self) -> &'static str {
        match self {
            Command::Encode { .. } => ENCODE,
            Command::Decode { .. } => DECODE,
        }
    }
}

// ─── Errors ───────────────────────────────────────────────────────────────────

#[derive(Debug)]
enum ToolError {
    Io(io::Error),
    Edn(EdnError),
    Cbor(tps_minicbor::DecodeError),
    Diagnostic(DiagnosticError),
}

impl ToolError {
    /// A stable identifier for this failure, for a caller that branches on it.
    ///
    /// The `Display` text is written for a human and may be reworded; this is not, which is the
    /// whole reason the two are separate. `io` covers both ends -- an unreadable input and an
    /// unwritable output -- because [`at`] puts the failing path in the message, which is the
    /// part a caller could not work out for itself.
    fn kind(&self) -> &'static str {
        match self {
            ToolError::Io(_) => "io",
            ToolError::Edn(_) => "edn-parse",
            // Malformed CBOR reaches us through the diagnostic writer, which wraps the decode
            // error rather than replacing it. Unwrapping that one variant is what keeps a bad
            // input reported as `cbor-decode` whichever of the two paths it arrived by; the arm
            // below is then genuinely about rendering, not about the data.
            ToolError::Cbor(_) | ToolError::Diagnostic(DiagnosticError::Decode(_)) => "cbor-decode",
            ToolError::Diagnostic(_) => "cbor-diagnostic",
        }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Io(e) => write!(f, "I/O error: {e}"),
            ToolError::Edn(e) => write!(f, "EDN parse error: {e}"),
            ToolError::Cbor(e) => write!(f, "CBOR decode error: {e}"),
            ToolError::Diagnostic(e) => write!(f, "CBOR diagnostic error: {e}"),
        }
    }
}

impl std::error::Error for ToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ToolError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ToolError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<EdnError> for ToolError {
    fn from(e: EdnError) -> Self {
        Self::Edn(e)
    }
}
impl From<tps_minicbor::DecodeError> for ToolError {
    fn from(e: tps_minicbor::DecodeError) -> Self {
        Self::Cbor(e)
    }
}
impl From<DiagnosticError> for ToolError {
    fn from(e: DiagnosticError) -> Self {
        Self::Diagnostic(e)
    }
}

// ─── main ─────────────────────────────────────────────────────────────────────

fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    // Captured before `run` consumes the subcommand, since the failure envelope names it too.
    let command = cli.command.name();

    if let Err(e) = run(cli.command, json) {
        if json {
            // On stdout, with the successes: a caller reading one stream for a verdict should not
            // have to read a second one to discover there is not going to be a verdict.
            emit(json!({
                "command": command,
                "ok": false,
                "error": { "kind": e.kind(), "message": e.to_string() },
            }));
        } else {
            eprintln!("error: {e}");
        }
        std::process::exit(1);
    }
}

fn run(command: Command, json: bool) -> Result<(), ToolError> {
    match command {
        Command::Encode { file, output } => {
            let source = read_text(file.as_deref())?;
            let edn = source.trim();
            let cbor = parse_edn(edn)?;

            if json {
                // Binary never goes to stdout under `--json`, so with no `--output` the bytes
                // travel in the envelope as hex. That is the one form a caller can read back out
                // of a JSON string without a second tool.
                let cbor_hex = match output.as_deref() {
                    Some(path) => {
                        write_file(path, &cbor)?;
                        Value::Null
                    }
                    None => Value::from(to_hex(&cbor)),
                };
                emit(json!({
                    "command": ENCODE,
                    "ok": true,
                    "input": path_json(file.as_deref()),
                    // The EDN actually parsed, after trimming -- not the file on disk, whose
                    // length depends on how it was saved.
                    "edn_bytes": edn.len(),
                    "bytes": cbor.len(),
                    "cbor_hex": cbor_hex,
                    "output": path_json(output.as_deref()),
                }));
            } else {
                write_bytes(output.as_deref(), &cbor)?;
            }
        }
        Command::Decode { file, output } => {
            let cbor = read_bytes(file.as_deref())?;
            let dec = Decoder::new(&cbor);
            let mut edn = String::new();
            dec.write_diagnostic_all_fmt(&mut edn)?;

            if json {
                // The file keeps the trailing newline the text output has always ended with, so
                // `-o` produces the same bytes with or without `--json`. The inline string drops
                // it: it is a convention of a text stream, not part of the notation.
                let inline = match output.as_deref() {
                    Some(path) => {
                        write_file(path, format!("{edn}\n").as_bytes())?;
                        Value::Null
                    }
                    None => Value::from(edn.as_str()),
                };
                emit(json!({
                    "command": DECODE,
                    "ok": true,
                    "input": path_json(file.as_deref()),
                    "bytes": cbor.len(),
                    "edn_bytes": edn.len(),
                    "edn": inline,
                    "output": path_json(output.as_deref()),
                }));
            } else {
                edn.push('\n');
                write_text(output.as_deref(), &edn)?;
            }
        }
    }
    Ok(())
}

// ─── JSON helpers ────────────────────────────────────────────

/// Write `value` to stdout as one line.
fn emit(value: Value) {
    println!("{value}");
}

/// `path` as JSON, or `null` for the stdin/stdout default.
fn path_json(path: Option<&Path>) -> Value {
    match path {
        Some(p) => Value::from(p.display().to_string()),
        None => Value::Null,
    }
}

/// `data` as compact lowercase hex.
///
/// Unspaced, unlike `tps_cbor_core::convert::to_hex`, because this one exists to be fed back in:
/// `cddl check-cbor` reads a hex file, and a caller that cannot use the field as it stands has to
/// shell out to recover the bytes it was just given.
fn to_hex(data: &[u8]) -> String {
    let mut hex = String::with_capacity(data.len() * 2);
    for byte in data {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    hex
}

// ─── I/O helpers ─────────────────────────────────────────────────────────────

/// Attach `path` to an I/O failure.
///
/// `std::fs` does not. `fs::read("/nonexistent")` reports "No such file or directory (os error 2)"
/// and nothing more, so `edn-tool decode a.cbor -o b.edn` could say that about either file and a
/// reader of the message had no way to tell which. The `ErrorKind` is carried through unchanged;
/// only the text grows.
fn at(path: &Path, e: io::Error) -> ToolError {
    ToolError::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

fn read_text(path: Option<&Path>) -> Result<String, ToolError> {
    match path {
        Some(p) => fs::read_to_string(p).map_err(|e| at(p, e)),
        None => {
            let mut s = String::new();
            io::stdin().read_to_string(&mut s)?;
            Ok(s)
        }
    }
}

fn read_bytes(path: Option<&Path>) -> Result<Vec<u8>, ToolError> {
    match path {
        Some(p) => fs::read(p).map_err(|e| at(p, e)),
        None => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf)?;
            Ok(buf)
        }
    }
}

/// Write `data` to `path`.
///
/// The only `fs::write` in the file. `--json` needs a write that does *not* fall back to stdout,
/// because stdout is the envelope there, so the fallback had to come out of the write itself.
fn write_file(path: &Path, data: &[u8]) -> Result<(), ToolError> {
    fs::write(path, data).map_err(|e| at(path, e))
}

fn write_bytes(path: Option<&Path>, data: &[u8]) -> Result<(), ToolError> {
    match path {
        Some(p) => write_file(p, data),
        None => {
            io::stdout().write_all(data)?;
            Ok(())
        }
    }
}

fn write_text(path: Option<&Path>, text: &str) -> Result<(), ToolError> {
    write_bytes(path, text.as_bytes())
}
