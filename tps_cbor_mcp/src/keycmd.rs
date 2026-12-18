/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cbor-mcp key …`: the agent's own key store, mutated from a shell.
//!
//! Key *creation* is a subcommand and not a sixth tool, deliberately. A tool call is approved
//! against a schema and a JSON object; a shell command is approved against the literal text the
//! operator reads in the permission prompt. `cbor-mcp key generate --alias es256` says what it is
//! about to do in a form that needs no interpretation, and a tool that mints key material does
//! not.
//!
//! # The agent's store and no other
//!
//! There is no `--store user`, and that is a decision rather than an omission. The gate in
//! [`crate::keys`] refuses to say which of the operator's aliases exist -- "not enabled" covers
//! "not allowlisted" and "not there" alike, because an alias can name a customer or a product. A
//! `key list --store user` would answer exactly that question, and a `key generate --store user`
//! would write into a directory the server is otherwise forbidden to create. One rule, applying
//! everywhere, is easier to defend than one rule with an exception.
//!
//! # stdout
//!
//! These commands own stdout, which is the opposite of the serving case -- see
//! `CLAUDE.md`'s "stdout belongs to the protocol". Nothing is serving here: the process was
//! started by a human or by an agent's shell, it prints an answer, and it exits. `--json` puts a
//! machine-readable object there instead, including for failures, so an agent that called this
//! through a shell gets one thing to parse either way.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use serde_json::{Value, json};
use tps_cbor_core::cose::keygen::GenKeyKind;
use tps_cbor_core::keystore::{KeyMeta, KeyStore, Overwrite};

use crate::config::Config;

/// Managing the keys the agent owns.
#[derive(Subcommand, Debug, Clone)]
pub enum KeyCommand {
    /// Generate a fresh keypair in the agent's own key store
    Generate {
        /// Name for the key, as the tools will refer to it: letters, digits, `-` and `_`
        #[arg(long, value_name = "ALIAS")]
        alias: String,

        /// Which kind of key: ec2-p256, ec2-p384, ec2-p521, okp-ed25519, okp-x25519
        ///
        /// Only ec2-p256 and okp-ed25519 can sign here; the other three are generated for
        /// export. okp-x25519 is key agreement and carries no algorithm.
        #[arg(long, value_name = "KIND", default_value = "ec2-p256")]
        alg: GenKeyKind,

        /// Replace an existing key of the same alias
        #[arg(long)]
        force: bool,

        /// Print one JSON object instead of prose
        #[arg(long)]
        json: bool,
    },

    /// List the keys in the agent's own key store
    List {
        /// Print one JSON object instead of prose
        #[arg(long)]
        json: bool,
    },

    /// Import an existing COSE_Key file into the agent's own key store
    Import {
        /// Name for the key, as the tools will refer to it
        #[arg(long, value_name = "ALIAS")]
        alias: String,

        /// The COSE_Key file to import, as CBOR
        #[arg(long, value_name = "FILE")]
        key: PathBuf,

        /// Replace an existing key of the same alias
        #[arg(long)]
        force: bool,

        /// Print one JSON object instead of prose
        #[arg(long)]
        json: bool,
    },
}

impl KeyCommand {
    /// Whether this invocation asked for JSON, which decides the shape of failures too.
    fn json(&self) -> bool {
        match self {
            Self::Generate { json, .. } | Self::List { json } | Self::Import { json, .. } => *json,
        }
    }
}

/// Run `command`, writing its answer to `out`. `false` means the process should exit non-zero.
///
/// Failures are written to `out` under `--json` and to stderr otherwise, because the two callers
/// want different things: a human reads a sentence on the stream that is not the answer, and an
/// agent driving this through a shell wants one object to parse whatever happened.
pub fn execute(command: &KeyCommand, config: &Config, out: &mut impl Write) -> bool {
    match run(command, config, out) {
        Ok(()) => true,
        Err(message) => {
            if command.json() {
                let _ = writeln!(out, "{}", json!({ "error": message }));
            } else {
                eprintln!("cbor-mcp: {message}");
            }
            false
        }
    }
}

/// The work, with failures as a sentence for [`execute`] to place.
fn run(command: &KeyCommand, config: &Config, out: &mut impl Write) -> Result<(), String> {
    let dir = config.agent_keys.clone();
    match command {
        KeyCommand::Generate {
            alias,
            alg,
            force,
            json,
        } => {
            let mut store = open(&dir)?;
            vacant(&store, alias, *force)?;
            let meta = store
                .generate(alias, *alg, created_stamp("generated"), overwrite(*force))
                .map_err(|e| format!("cannot generate `{alias}`: {e}"))?;
            if *json {
                let mut object = describe(&meta);
                object["kind"] = json!(alg.id());
                emit(out, &envelope(&dir, object))
            } else {
                writeln!(
                    out,
                    "generated `{alias}` as {} in the agent key store at {}\n{}",
                    alg.label(),
                    dir.display(),
                    row(&meta)
                )
                .map_err(written)
            }
        }

        KeyCommand::List { json } => {
            let store = open(&dir)?;
            let keys = store.list();
            if *json {
                let object = json!({ "keys": keys.iter().map(describe).collect::<Vec<_>>() });
                emit(out, &envelope(&dir, object))
            } else if keys.is_empty() {
                writeln!(
                    out,
                    "no keys in the agent key store at {}\nmake one with: cbor-mcp key generate \
                     --alias <ALIAS>",
                    dir.display()
                )
                .map_err(written)
            } else {
                writeln!(
                    out,
                    "{} key{} in the agent key store at {}",
                    keys.len(),
                    if keys.len() == 1 { "" } else { "s" },
                    dir.display()
                )
                .map_err(written)?;
                for meta in keys {
                    writeln!(out, "{}", row(meta)).map_err(written)?;
                }
                Ok(())
            }
        }

        KeyCommand::Import {
            alias,
            key,
            force,
            json,
        } => {
            // Before the file is even read. Copying `<user store>/<alias>.cbor` into the agent's
            // freely readable store would undo the whole gate in one command, and the filename is
            // guessable, so the alias allowlist alone does not cover it. `source.rs` refuses a
            // tool's `path` the same way and for the same reason.
            if config.is_under_user_keys(key) {
                return Err(
                    "that file is inside your own key store; the agent's store is separate on \
                     purpose. Share a key with --user-keys=allow:<alias> instead of copying it"
                        .to_owned(),
                );
            }
            let bytes =
                std::fs::read(key).map_err(|e| format!("cannot read {}: {e}", key.display()))?;

            let mut store = open(&dir)?;
            vacant(&store, alias, *force)?;
            store
                .import(alias, &bytes, created_stamp("imported"), overwrite(*force))
                .map_err(|e| format!("cannot import `{alias}`: {e}"))?;
            // `import` returns no metadata, and re-reading it is the only way to report what the
            // store decided the key *is* -- which is the half of the answer worth having, since a
            // file that decoded is not necessarily the kind of key the operator meant.
            let meta = store
                .meta(alias)
                .ok_or_else(|| format!("`{alias}` was imported and then not found"))?;

            if *json {
                let mut object = describe(meta);
                object["source"] = json!(key.display().to_string());
                emit(out, &envelope(&dir, object))
            } else {
                writeln!(
                    out,
                    "imported {} as `{alias}` in the agent key store at {}\n{}",
                    key.display(),
                    dir.display(),
                    row(meta)
                )
                .map_err(written)
            }
        }
    }
}

/// Open the agent's store, saying which directory failed.
fn open(dir: &Path) -> Result<KeyStore, String> {
    KeyStore::open(dir)
        .map_err(|e| format!("cannot open the agent key store at {}: {e}", dir.display()))
}

/// Refuse an accidental overwrite, naming the flag that permits it.
///
/// The store refuses too, through [`Overwrite::Refuse`], and that remains the authority. This is
/// here for the wording: `KeyStoreError::AliasExists` does not know that `--force` is the answer,
/// and a key is the one thing in this store that cannot be reconstructed after it is replaced.
fn vacant(store: &KeyStore, alias: &str, force: bool) -> Result<(), String> {
    if !force && store.contains(alias) {
        return Err(format!(
            "`{alias}` is already in the agent key store; pass --force to replace it, which \
             destroys the key that is there now"
        ));
    }
    Ok(())
}

fn overwrite(force: bool) -> Overwrite {
    if force {
        Overwrite::Replace
    } else {
        Overwrite::Refuse
    }
}

/// One key as a line, with the fields in the order a reader scans them.
fn row(meta: &KeyMeta) -> String {
    format!(
        "  {:<20} {:<10} {:<9} alg {:<4} {:<8} {}",
        meta.alias,
        meta.key_type,
        meta.curve.as_deref().unwrap_or("-"),
        meta.algorithm
            .map_or_else(|| "-".to_owned(), |alg| alg.to_string()),
        if meta.has_private {
            "private"
        } else {
            "public"
        },
        meta.created_at,
    )
}

/// One key as JSON, with every field always present.
///
/// `null` rather than an absent key: a caller that has to test for presence *and* for null has
/// two shapes to handle, and the human format already varies its line count by key type.
fn describe(meta: &KeyMeta) -> Value {
    json!({
        "alias": meta.alias,
        "key_type": meta.key_type,
        "algorithm": meta.algorithm,
        "curve": meta.curve,
        "has_private": meta.has_private,
        "created_at": meta.created_at,
    })
}

/// Wrap a result in the fields every `key` answer carries.
///
/// `store` is stated rather than implied even though there is only one: an agent reading this back
/// should not have to know the rule to know which store it is looking at.
fn envelope(dir: &Path, mut object: Value) -> Value {
    object["store"] = json!("agent");
    object["dir"] = json!(dir.display().to_string());
    object
}

fn emit(out: &mut impl Write, value: &Value) -> Result<(), String> {
    writeln!(out, "{value}").map_err(written)
}

fn written(e: std::io::Error) -> String {
    format!("cannot write the answer: {e}")
}

/// When this happened, in the format the key store already holds.
///
/// Ported from `tps_cbor_ide/src/main.rs:4532-4537` rather than depended on: that crate is its own
/// workspace, and `KeyMeta::created_at` is a caller-supplied string precisely so that there is no
/// clock in `tps_cbor_core`. Unix seconds and no date library, so the stamp a key gets here is
/// byte-comparable with the stamp the IDE gives one.
fn created_stamp(what: &str) -> String {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => format!("{what} at {} (Unix seconds)", since.as_secs()),
        Err(_) => what.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UserKeyPolicy;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("cbor-mcp-keycmd-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir
    }

    /// A configuration whose every directory is under `dir`, so no test reaches a real one.
    fn config(dir: &Path) -> Config {
        Config::resolve(
            Some(dir.join("agent-keys")),
            UserKeyPolicy::Hidden,
            Some(dir.join("artifacts")),
        )
        .expect("explicit directories always resolve")
        .with_user_keys_dir(Some(dir.join("user-keys")))
    }

    /// Run a command and return what it put on `out`, with the exit decision.
    fn exec(command: &KeyCommand, config: &Config) -> (bool, String) {
        let mut out = Vec::new();
        let ok = execute(command, config, &mut out);
        (ok, String::from_utf8(out).expect("UTF-8 output"))
    }

    fn generate(alias: &str, force: bool, json: bool) -> KeyCommand {
        KeyCommand::Generate {
            alias: alias.to_owned(),
            alg: GenKeyKind::Ec2P256,
            force,
            json,
        }
    }

    #[test]
    fn a_generated_key_is_reported_and_then_listed() {
        let dir = scratch("generate");
        let config = config(&dir);

        let (ok, out) = exec(&generate("es256", false, false), &config);
        assert!(ok, "{out}");
        assert!(out.contains("generated `es256`"), "{out}");
        assert!(out.contains("EC2 / P-256 (ES256)"), "{out}");
        assert!(
            out.contains("private"),
            "the key is usable for signing: {out}"
        );

        let (ok, listed) = exec(&KeyCommand::List { json: false }, &config);
        assert!(ok, "{listed}");
        assert!(
            listed.starts_with("1 key in the agent key store"),
            "{listed}"
        );
        assert!(listed.contains("es256"), "{listed}");
        assert!(listed.contains("P-256"), "{listed}");
    }

    /// The private scalar is in the store and must not be in the answer. The thing a `key`
    /// command prints ends up in a transcript exactly like a tool result does.
    #[test]
    fn no_command_prints_key_material() {
        let dir = scratch("material");
        let config = config(&dir);
        let (_, generated) = exec(&generate("es256", false, true), &config);
        let (_, listed) = exec(&KeyCommand::List { json: true }, &config);

        let store = KeyStore::open(&config.agent_keys).expect("the store");
        let bytes = store.load("es256").expect("the key");
        let hex = tps_cbor_core::convert::to_hex(&bytes).replace(' ', "");
        for out in [&generated, &listed] {
            assert!(!out.contains(&hex), "{out}");
        }
    }

    /// An empty store is an answer, not an error, and says how to stop being empty.
    #[test]
    fn an_empty_store_says_how_to_fill_it() {
        let dir = scratch("empty");
        let config = config(&dir);
        let (ok, out) = exec(&KeyCommand::List { json: false }, &config);
        assert!(ok, "{out}");
        assert!(out.starts_with("no keys in the agent key store"), "{out}");
        assert!(out.contains("cbor-mcp key generate"), "{out}");

        let (ok, out) = exec(&KeyCommand::List { json: true }, &config);
        assert!(ok, "{out}");
        let value: Value = serde_json::from_str(&out).expect("one JSON object");
        assert_eq!(value["keys"].as_array().expect("an array").len(), 0);
        assert_eq!(value["store"], "agent");
    }

    /// Replacing a key destroys it, so it takes a flag, and the refusal names the flag.
    #[test]
    fn an_existing_alias_is_not_overwritten_without_force() {
        let dir = scratch("force");
        let config = config(&dir);
        assert!(exec(&generate("es256", false, false), &config).0);

        let first = KeyStore::open(&config.agent_keys)
            .expect("the store")
            .load("es256")
            .expect("the key")
            .to_vec();

        let (ok, out) = exec(&generate("es256", false, true), &config);
        assert!(!ok, "{out}");
        let value: Value = serde_json::from_str(&out).expect("a JSON failure");
        let message = value["error"].as_str().expect("a message");
        assert!(message.contains("--force"), "{message}");
        assert_eq!(
            KeyStore::open(&config.agent_keys)
                .expect("the store")
                .load("es256")
                .expect("the key")
                .to_vec(),
            first,
            "a refused generate replaced the key anyway"
        );

        let (ok, out) = exec(&generate("es256", true, false), &config);
        assert!(ok, "{out}");
        assert_ne!(
            KeyStore::open(&config.agent_keys)
                .expect("the store")
                .load("es256")
                .expect("the key")
                .to_vec(),
            first,
            "--force did not replace the key"
        );
    }

    /// An alias that could become a path is refused, and by the store's own rule rather than a
    /// second copy of it.
    #[test]
    fn an_alias_that_could_become_a_path_is_refused() {
        let dir = scratch("alias");
        let config = config(&dir);
        for alias in ["../keys/secret", "a/b", "a.cbor", ""] {
            let (ok, out) = exec(&generate(alias, false, false), &config);
            assert!(!ok, "{alias:?} was accepted: {out}");
        }
    }

    /// Import exists so that a key made elsewhere can be used here. A round trip through it must
    /// give the tools the same key.
    #[test]
    fn an_imported_key_keeps_its_kind_and_its_bytes() {
        let dir = scratch("import");
        let config = config(&dir);
        let bytes =
            tps_cbor_core::cose::keygen::generate_cose_key(GenKeyKind::OkpEd25519).expect("a key");
        let file = dir.join("ed25519.cbor");
        std::fs::write(&file, &*bytes).expect("written");

        let (ok, out) = exec(
            &KeyCommand::Import {
                alias: "ed".to_owned(),
                key: file.clone(),
                force: false,
                json: true,
            },
            &config,
        );
        assert!(ok, "{out}");
        let value: Value = serde_json::from_str(&out).expect("one JSON object");
        assert_eq!(value["alias"], "ed");
        assert_eq!(value["key_type"], "OKP");
        assert_eq!(value["curve"], "Ed25519");
        assert_eq!(value["algorithm"], -8);
        assert_eq!(value["has_private"], true);
        assert_eq!(value["source"], file.display().to_string());

        let store = KeyStore::open(&config.agent_keys).expect("the store");
        assert_eq!(store.load("ed").expect("the key").to_vec(), bytes.to_vec());
    }

    /// The hole this command would otherwise open: the gate decides which of the operator's
    /// aliases the agent may *use*, and a file copy would make that decision irrelevant. The
    /// filename is `<store>/<alias>.cbor`, which is guessable, so refusing by path is the only
    /// place this can be caught.
    #[test]
    fn a_key_file_inside_the_user_store_is_not_importable() {
        let dir = scratch("gate");
        let config = config(&dir);
        let user_keys = dir.join("user-keys");
        let mut store = KeyStore::open(&user_keys).expect("a store");
        store
            .generate(
                "customer-acme",
                GenKeyKind::Ec2P256,
                "test",
                Overwrite::Refuse,
            )
            .expect("a key");

        let (ok, out) = exec(
            &KeyCommand::Import {
                alias: "borrowed".to_owned(),
                key: user_keys.join("customer-acme.cbor"),
                force: false,
                json: true,
            },
            &config,
        );
        assert!(!ok, "the gate was bypassed by a file copy: {out}");
        let value: Value = serde_json::from_str(&out).expect("a JSON failure");
        let message = value["error"].as_str().expect("a message");
        assert!(message.contains("your own key store"), "{message}");
        assert!(message.contains("--user-keys"), "{message}");
        assert!(
            !KeyStore::open(&config.agent_keys)
                .expect("the store")
                .contains("borrowed"),
            "the key was imported anyway"
        );
    }

    /// Every kind the core can mint is reachable from the command line, because a kind that
    /// cannot be generated here has to be generated somewhere else and imported.
    #[test]
    fn every_key_kind_is_nameable_on_the_command_line() {
        let dir = scratch("kinds");
        let config = config(&dir);
        for kind in GenKeyKind::ALL {
            assert_eq!(
                kind.id().parse::<GenKeyKind>().expect("its own id parses"),
                kind
            );
            let (ok, out) = exec(
                &KeyCommand::Generate {
                    alias: kind.id().replace('-', "_"),
                    alg: kind,
                    force: false,
                    json: true,
                },
                &config,
            );
            assert!(ok, "{}: {out}", kind.id());
            let value: Value = serde_json::from_str(&out).expect("one JSON object");
            assert_eq!(value["kind"], kind.id());
            assert_eq!(value["algorithm"], json!(kind.algorithm()));
        }
        let (_, listed) = exec(&KeyCommand::List { json: true }, &config);
        let value: Value = serde_json::from_str(&listed).expect("one JSON object");
        assert_eq!(value["keys"].as_array().expect("an array").len(), 5);
    }

    /// The stamp is the IDE's, so a key generated here and one generated there read the same.
    #[test]
    fn the_created_stamp_is_unix_seconds_and_says_so() {
        let stamp = created_stamp("generated");
        assert!(stamp.starts_with("generated at "), "{stamp}");
        assert!(stamp.ends_with(" (Unix seconds)"), "{stamp}");
        let seconds = stamp
            .trim_start_matches("generated at ")
            .trim_end_matches(" (Unix seconds)")
            .parse::<u64>()
            .expect("a number of seconds");
        // Later than the commit that introduced this, and not a millisecond count.
        assert!(
            (1_700_000_000..10_000_000_000).contains(&seconds),
            "{stamp}"
        );
    }
}
