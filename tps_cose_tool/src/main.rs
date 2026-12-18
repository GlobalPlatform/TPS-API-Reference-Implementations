/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cose-tool`: COSE_Sign1 and COSE_Encrypt0 from the command line.
//!
//! # Machine-readable output
//!
//! Four of the five commands write a *document* to stdout -- a COSE message, a recovered payload,
//! a plaintext -- so by default there is nowhere to report a size, a path or a failure without
//! corrupting it. `--json` puts the document inside a one-line envelope instead; see
//! [`crate::report`].
//!
//! Two of the five also have a *verdict*, and it is not the same thing as success. A COSE_Sign1
//! that does not verify has been processed correctly: the answer is "no". So `sign1 verify` and
//! `encrypt0 decrypt` report `ok: true, valid: false` there, and release no payload -- an
//! unauthenticated plaintext must not reach a caller that might act on it, which is the whole
//! point of the operation.

use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand};

mod commands;
mod error;
mod io;
mod report;

use commands::{encrypt0, key, sign1};
use error::CliError;

#[derive(Parser)]
#[command(name = "cose_tool", about = "COSE_Sign1 and COSE_Encrypt0 operations")]
struct Cli {
    /// Report the operation as one line of JSON on stdout instead of as prose and raw bytes
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// COSE_Sign1 operations
    Sign1 {
        #[command(subcommand)]
        subcommand: Sign1Commands,
    },
    /// COSE_Encrypt0 operations
    Encrypt0 {
        #[command(subcommand)]
        subcommand: Encrypt0Commands,
    },
    /// COSE key utilities
    Key {
        #[command(subcommand)]
        subcommand: KeyCommands,
    },
}

#[derive(Subcommand)]
enum Sign1Commands {
    /// Sign a payload and produce a COSE_Sign1 message
    Sign {
        /// COSE key file (CBOR, EC2 P-256 or OKP Ed25519 private key)
        #[arg(long)]
        key: PathBuf,
        /// Payload file (default: stdin)
        #[arg(long)]
        input: Option<PathBuf>,
        /// Output file for signed COSE message (default: stdout binary)
        #[arg(long)]
        output: Option<PathBuf>,
        /// External AAD as hex string (default: empty)
        #[arg(long)]
        aad: Option<String>,
    },
    /// Verify a COSE_Sign1 message
    Verify {
        /// COSE key file (CBOR, EC2 P-256 or OKP Ed25519 key, public or private)
        #[arg(long)]
        key: PathBuf,
        /// COSE_Sign1 binary file (default: stdin)
        #[arg(long)]
        input: Option<PathBuf>,
        /// Write payload to file (if omitted: hex to stdout)
        #[arg(long)]
        output: Option<PathBuf>,
        /// External AAD as hex string (default: empty)
        #[arg(long)]
        aad: Option<String>,
    },
}

#[derive(Subcommand)]
enum Encrypt0Commands {
    /// Encrypt plaintext and produce a COSE_Encrypt0 message
    Encrypt {
        /// COSE key file (CBOR, Symmetric key)
        #[arg(long)]
        key: PathBuf,
        /// Plaintext file (default: stdin)
        #[arg(long)]
        input: Option<PathBuf>,
        /// Output file for COSE message (default: stdout binary)
        #[arg(long)]
        output: Option<PathBuf>,
        /// Encryption algorithm: a128gcm (default), a128ccm-16-64-128, etc.
        #[arg(long)]
        alg: Option<String>,
        /// Nonce/IV as hex string (if omitted: randomly generated)
        #[arg(long)]
        nonce: Option<String>,
        /// External AAD as hex string (default: empty)
        #[arg(long)]
        aad: Option<String>,
    },
    /// Decrypt a COSE_Encrypt0 message
    Decrypt {
        /// COSE key file (CBOR, Symmetric key)
        #[arg(long)]
        key: PathBuf,
        /// COSE_Encrypt0 binary file (default: stdin)
        #[arg(long)]
        input: Option<PathBuf>,
        /// Plaintext output file (if omitted: hex to stdout)
        #[arg(long)]
        output: Option<PathBuf>,
        /// External AAD as hex string (default: empty)
        #[arg(long)]
        aad: Option<String>,
    },
}

#[derive(Subcommand)]
enum KeyCommands {
    /// Display information about a COSE key file
    Info {
        /// COSE key file to inspect
        key_file: PathBuf,
    },
}

impl Commands {
    /// This command's name, as a caller would type it.
    ///
    /// Echoed into every response, including a failure, so that a response identifies itself once
    /// it is out of the shell that produced it. Both halves are included -- `sign1 verify`, not
    /// `verify` -- because `verify` alone does not say what was verified.
    fn name(&self) -> &'static str {
        match self {
            Commands::Sign1 { subcommand } => match subcommand {
                Sign1Commands::Sign { .. } => "sign1 sign",
                Sign1Commands::Verify { .. } => "sign1 verify",
            },
            Commands::Encrypt0 { subcommand } => match subcommand {
                Encrypt0Commands::Encrypt { .. } => "encrypt0 encrypt",
                Encrypt0Commands::Decrypt { .. } => "encrypt0 decrypt",
            },
            Commands::Key { subcommand } => match subcommand {
                KeyCommands::Info { .. } => "key info",
            },
        }
    }
}

/// What a command concluded, where concluding is not the same as succeeding.
///
/// [`Outcome::NotAuthentic`] is a verdict: the signature did not verify, or the AEAD tag did not
/// check. The command did its job and the answer is no. It exits 1 like a failure, but it has
/// already reported itself, so `main` must not report it a second time -- and it is *not* an
/// [`CliError`], because an error carries no verdict and this is nothing but a verdict.
enum Outcome {
    Done,
    NotAuthentic,
}

fn main() {
    let cli = Cli::parse();
    let json = cli.json;

    // Captured before `run` consumes the command, so a failure can still name what failed.
    let command = cli.command.name();

    match run(cli.command, json) {
        Ok(Outcome::Done) => {}
        Ok(Outcome::NotAuthentic) => exit(1),
        Err(e) => {
            // Under `--json` the report goes to stdout with everything else: one line, one
            // stream, whatever happened. Returning `Result` from `main` instead -- as this did
            // until now -- hands the error to the runtime, which `Debug`-prints it, so
            // `cose-tool key info missing` said `Error: Io(Os { code: 2, .. })` and the
            // `#[error(...)]` strings in `error.rs` never reached anybody.
            if json {
                report::emit(report::failure(command, &e));
            } else {
                eprintln!("error: {e}");
            }
            exit(1);
        }
    }
}

fn run(command: Commands, json: bool) -> Result<Outcome, CliError> {
    match command {
        Commands::Sign1 { subcommand } => match subcommand {
            Sign1Commands::Sign {
                key,
                input,
                output,
                aad,
            } => sign1::sign(
                sign1::SignArgs {
                    key,
                    input,
                    output,
                    aad,
                },
                json,
            ),
            Sign1Commands::Verify {
                key,
                input,
                output,
                aad,
            } => sign1::verify(
                sign1::VerifyArgs {
                    key,
                    input,
                    output,
                    aad,
                },
                json,
            ),
        },
        Commands::Encrypt0 { subcommand } => match subcommand {
            Encrypt0Commands::Encrypt {
                key,
                input,
                output,
                alg,
                nonce,
                aad,
            } => encrypt0::encrypt(
                encrypt0::EncryptArgs {
                    key,
                    input,
                    output,
                    alg,
                    nonce,
                    aad,
                },
                json,
            ),
            Encrypt0Commands::Decrypt {
                key,
                input,
                output,
                aad,
            } => encrypt0::decrypt(
                encrypt0::DecryptArgs {
                    key,
                    input,
                    output,
                    aad,
                },
                json,
            ),
        },
        Commands::Key { subcommand } => match subcommand {
            KeyCommands::Info { key_file } => key::info(key::InfoArgs { key: key_file }, json),
        },
    }
}
