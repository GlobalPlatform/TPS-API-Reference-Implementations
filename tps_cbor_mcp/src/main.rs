/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cbor-mcp`: the server's command line.
//!
//! The arguments are the whole of the security policy, and they are set once in the MCP client's
//! configuration because an MCP server has no way to prompt its operator. See
//! [`tps_cbor_mcp::config`] for what each one gates.
//!
//! The subcommand is optional, and that is load-bearing rather than tidy: a bare `cbor-mcp` must
//! go on serving, because that is what every MCP client configuration already says. Adding a
//! required subcommand would have broken each one of them at the next build.

use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::process::exit;

use clap::{Parser, Subcommand};
use tps_cbor_mcp::config::{Config, UserKeyPolicy};
use tps_cbor_mcp::keycmd::{self, KeyCommand};
use tps_cbor_mcp::{Server, rpc};

#[derive(Parser)]
#[command(
    name = "cbor-mcp",
    about = "Model Context Protocol server for CBOR, CDDL and COSE",
    long_about = "With no subcommand, speaks JSON-RPC 2.0 over stdin and stdout, one message per \
                  line, and is normally started by an MCP client rather than by hand. stdout \
                  carries the protocol; diagnostics go to stderr.\n\nThe `key` subcommand manages \
                  the agent's own key store from a shell, where the permission prompt shows you \
                  the literal command.",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Directory holding the agent's own keys (default: `<config>`/tps-cbor/agent-keys)
    ///
    /// Global, so that it means the same thing to `cbor-mcp key generate` as it does to the
    /// server: a key put in one directory and looked for in another is the confusing half of a
    /// day.
    #[arg(long, value_name = "DIR", global = true)]
    agent_keys: Option<PathBuf>,

    /// Keys from your own store the agent may use: `allow:alias[,alias…]`
    ///
    /// Omit this and your key store is invisible: not listed, not usable, and not named in any
    /// error. There is no `all` -- name the keys you mean. An alias can itself identify a
    /// customer or a product, which is why a non-allowlisted one is never mentioned at all.
    #[arg(long, value_name = "POLICY", value_parser = UserKeyPolicy::parse)]
    user_keys: Option<UserKeyPolicy>,

    /// Directory for signed and encrypted artifacts (default: `<temp>`/cbor-mcp/`<pid>`)
    #[arg(long, value_name = "DIR")]
    artefact_dir: Option<PathBuf>,

    /// Where your own key store is, if it is not at `<config>`/tps-cbor/keys
    ///
    /// Only consulted for the aliases `--user-keys` names. Without that, this directory is not
    /// read and not created. Global, because `key import` refuses a file inside it.
    #[arg(long, value_name = "DIR", global = true)]
    user_keys_dir: Option<PathBuf>,

    /// The extracted IETF CDDL corpus (default: the copy in this checkout's tps_cddl)
    #[arg(long, value_name = "DIR")]
    corpus_dir: Option<PathBuf>,
}

/// What to do instead of serving.
#[derive(Subcommand)]
enum Command {
    /// Manage the agent's own key store
    #[command(subcommand)]
    Key(KeyCommand),
}

fn main() {
    let cli = Cli::parse();

    let config = match Config::resolve(
        cli.agent_keys,
        cli.user_keys.unwrap_or_default(),
        cli.artefact_dir,
    ) {
        Ok(config) => config,
        Err(message) => fail(&message),
    }
    .with_user_keys_dir(cli.user_keys_dir)
    .with_corpus_dir(cli.corpus_dir);

    // Refused rather than warned about: the gate decides which of the operator's aliases cross
    // the boundary, and it is void if the agent's freely writable store is that same directory.
    // Asked of the resolved config, so that it is the directory actually in force that is checked
    // and not the default one.
    if config.is_under_user_keys(&config.agent_keys) {
        fail(
            "--agent-keys points at your own key store; give the agent a directory of its own, \
             and name the keys it may borrow with --user-keys",
        );
    }

    // A `key` command prints an answer and exits. No banner: the policy belongs to a session, and
    // the directory that matters here is named in the answer itself.
    if let Some(Command::Key(command)) = &cli.command {
        let mut out = io::stdout().lock();
        let ok = keycmd::execute(command, &config, &mut out);
        // Flushed explicitly: `exit` does not run destructors, so a buffered answer would be lost
        // on the failure path.
        let _ = out.flush();
        exit(if ok { 0 } else { 1 });
    }

    eprintln!("{}", config.banner());

    let mut server = Server::new(config);
    // stdout is locked for the life of the session: it is the protocol, and nothing else in this
    // process may write to it.
    let input = BufReader::new(io::stdin().lock());
    if let Err(e) = rpc::serve(input, io::stdout().lock(), &mut server) {
        // A broken pipe is how a client shuts a server down abruptly -- it stopped reading. Not
        // an error worth a non-zero status.
        if e.kind() == io::ErrorKind::BrokenPipe {
            return;
        }
        fail(&format!("transport failed: {e}"));
    }
}

/// Report on stderr and stop. Never stdout: a client parses that as a protocol message.
fn fail(message: &str) -> ! {
    eprintln!("cbor-mcp: {message}");
    exit(2);
}
