/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! A Model Context Protocol server over [`tps_cbor_core`], exposing CBOR, CDDL and COSE work to
//! an agent as bounded, offset-bearing answers.
//!
//! # What this crate is
//!
//! JSON-RPC contact, the keystore gate, and output bounding. Nothing else. Every domain
//! operation is `tps_cbor_core`'s, for the reason `tps_cbor_ide/CLAUDE.md` gives: a validation
//! rule or a span calculation written in a frontend is a second implementation of it, and this
//! is the third frontend.
//!
//! # The two problems it exists to solve
//!
//! **No offsets.** The CLI reports `mismatch at Report: expected map matching schema, got map of
//! 3 keys` -- no path, no byte offset, no failing rule -- while the TUI and the IDE both consume
//! `tps_cbor_core::cddl::trace` and show offsets with jump-to-position. A byte offset is
//! precisely the thing an agent cannot work out for itself.
//!
//! **Unbounded output.** Diagnostic notation runs two to three times the size of the CBOR it
//! describes: `examples/large_uint_array.cbor` is 196,333 bytes of CBOR, 382,108 bytes through
//! `edn-tool decode`, which emits it on one line, and 578,716 through the pretty-printed render
//! `cbor_inspect` measures -- 95,000 to 145,000 tokens. The caller cannot tell which case it has before looking, so every
//! unbounded decode is a gamble on flooding its own context. Every tool here is bounded and says
//! what it elided.
//!
//! # Not for embedded targets
//!
//! Exempt from the workspace's no_std requirement, like `tps_cbor_core` and `tps_cbor_tui`: this
//! is a developer tool, filesystem- and stdio-bound throughout, and `publish = false`. The
//! libraries underneath it -- `tps_minicbor`, `tps_cddl`, `tps_cose` -- stay `no_std`-capable.
//!
//! # Running it
//!
//! The protocol is newline-delimited JSON-RPC on stdin and stdout, so a session can be driven by
//! hand with no client at all:
//!
//! ```bash
//! printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
//!               '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
//!   | cbor-mcp
//! ```
//!
//! **stdout belongs to the protocol.** Every diagnostic goes to stderr; one stray `println!`
//! corrupts the session. The one exception is [`keycmd`], where nothing is serving: a
//! `cbor-mcp key …` invocation prints an answer and exits, and that answer is stdout's whole
//! content.

pub mod check;
pub mod config;
pub mod corpus;
pub mod inspect;
pub mod keycmd;
pub mod keys;
pub mod reply;
pub mod rpc;
pub mod server;
pub mod sign;
pub mod source;
pub mod tools;

pub use config::{Config, UserKeyPolicy};
pub use server::{SERVER_NAME, SERVER_VERSION, Server};
