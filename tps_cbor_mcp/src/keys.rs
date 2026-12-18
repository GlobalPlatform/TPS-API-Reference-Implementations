/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Reaching a key, subject to the launch policy.
//!
//! Two stores, and they are not symmetrical. The agent's own store is its own: it may list it,
//! load from it and write to it. The operator's store is default-deny and *invisible*, which is a
//! stronger property than refused:
//!
//! * A non-permitted alias gets the same answer as an alias that does not exist. "Not enabled"
//!   covers both, so a caller cannot probe for which aliases the operator owns. An alias can name
//!   a customer or a product, so its *existence* is the secret.
//! * Nothing counts the operator's keys. A count is a disclosure: "3 keys you may not use" says
//!   there are three.
//! * The store is not even opened unless the policy permits at least one alias.
//!   [`KeyStore::open`] creates the directory if it is absent, and a server that silently created
//!   `<config>/tps-cbor/keys` on a machine that had none would be inventing state the operator
//!   never asked for.
//!
//! Key *bytes* stop here. They are loaded as [`Zeroizing`], handed to `tps_cbor_core::cose::ops`,
//! and never put in a reply.

use serde_json::Value;
use tps_cbor_core::keystore::{KeyStore, validate_alias};
use zeroize::Zeroizing;

use crate::config::Config;
use crate::reply::{ToolError, failed};
use crate::rpc::RpcError;
use crate::tools::optional_str;

/// What a non-permitted alias is told, whatever the reason.
///
/// One sentence for "the policy is Hidden", "the policy does not name this alias" and "there is
/// no such key", because a caller that could tell those apart could enumerate the operator's
/// store one guess at a time.
const NOT_ENABLED: &str = "the user key store is not enabled for that alias. The operator shares \
                           a key by naming it at launch: --user-keys=allow:<alias>.";

/// Which store a request named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Store {
    /// The agent's own store, freely readable and writable.
    #[default]
    Agent,
    /// The operator's store, reachable only for the aliases the policy names.
    User,
}

impl Store {
    /// A name for the store, for a reply that has to say which one it used.
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::User => "user",
        }
    }
}

/// The `store` argument, defaulting to the agent's own.
///
/// A misspelling is a request error rather than a failure: the schema declares an enumeration, so
/// a value outside it is a malformed call, and naming the two choices back is more useful than a
/// silent fall back to `agent` -- which would quietly answer a question about the wrong store.
pub fn requested(params: &Value) -> Result<Store, RpcError> {
    match optional_str(params, "store")? {
        None | Some("agent") => Ok(Store::Agent),
        Some("user") => Ok(Store::User),
        Some(other) => Err(RpcError::invalid_params(format!(
            "`store` must be \"agent\" or \"user\", not {other:?}"
        ))),
    }
}

/// Open the agent's own store.
pub fn agent_store(config: &Config) -> Result<KeyStore, ToolError> {
    KeyStore::open(&config.agent_keys).map_err(|e| {
        ToolError::Failed(format!(
            "cannot open the agent key store at {}: {e}",
            config.agent_keys.display()
        ))
    })
}

/// Every alias a request may use from `store`, in the order a trial should try them.
///
/// For the agent's store that is everything in it. For the operator's it is the allowlist,
/// intersected with what is actually there -- and the difference is never reported, because
/// "allowlisted but absent" and "allowlisted and present" are both things only the operator
/// should be able to tell apart.
pub fn candidates(config: &Config, store: Store) -> Result<Vec<String>, ToolError> {
    match store {
        Store::Agent => Ok(agent_store(config)?
            .list()
            .iter()
            .map(|meta| meta.alias.clone())
            .collect()),
        Store::User => {
            let permitted = config.user_keys.permitted();
            if permitted.is_empty() {
                // Not an error: a trial over no keys simply finds nothing. The caller is told
                // that in the reply, without a count of what it could not see.
                return Ok(Vec::new());
            }
            let opened = open_user_store(config)?;
            Ok(permitted
                .iter()
                .filter(|alias| opened.contains(alias))
                .cloned()
                .collect())
        }
    }
}

/// Load the COSE_Key bytes for `alias` from `store`.
///
/// The bytes are [`Zeroizing`]: they may hold a private scalar, and they must not outlive the
/// operation that needs them.
pub fn load(config: &Config, store: Store, alias: &str) -> Result<Zeroizing<Vec<u8>>, ToolError> {
    // Before anything touches the filesystem. `KeyStore::load` validates too -- this is an early
    // copy of the *call*, not of the rule -- so that a `../` alias cannot reach even as far as
    // being looked up in the allowlist.
    //
    // This is the one refusal that quotes the alias back, and it is safe to: a string that failed
    // `validate_alias` cannot name a key in either store, so repeating it says nothing about what
    // either store holds, and there is no other way to say what was wrong with it.
    if let Err(e) = validate_alias(alias) {
        return failed(format!("`{alias}` is not a usable alias: {e}"));
    }

    match store {
        Store::Agent => {
            let opened = agent_store(config)?;
            // Without the alias and without `KeyStoreError`'s text, which also carries it.
            // `CLAUDE.md`'s rule is unqualified -- a non-allowlisted alias appears in no response,
            // not even an error -- and the agent store is not an exception worth carving out:
            // echoing a guess back is a shape a reader has to reason about before trusting, and
            // the agent can read its own store for free. Nothing actionable is lost, because what
            // the caller needs next is the listing, which is named here.
            opened.load(alias).map_err(|_| {
                ToolError::Failed(
                    "no key of that alias in the agent store. `cbor-mcp key list` says what is \
                     there; `cbor-mcp key generate --alias <ALIAS>` makes one."
                        .to_owned(),
                )
            })
        }
        Store::User => {
            if !config.user_keys.permits(alias) {
                return failed(NOT_ENABLED);
            }
            let opened = open_user_store(config)?;
            // Deliberately the same sentence as a non-permitted alias. An allowlisted alias that
            // is absent is the operator's own misconfiguration, which they read off the startup
            // banner; telling the *caller* which allowlisted aliases exist would turn the
            // allowlist into an oracle for the rest of the store.
            opened
                .load(alias)
                .map_err(|_| ToolError::Failed(NOT_ENABLED.to_owned()))
        }
    }
}

/// Open the operator's store, which only happens once the policy permits something.
fn open_user_store(config: &Config) -> Result<KeyStore, ToolError> {
    if config.user_keys.permitted().is_empty() {
        return failed(NOT_ENABLED);
    }
    if !config.user_keys_dir.is_dir() {
        // Said without the path: the directory's location is not the caller's business, and the
        // operator sees it on the startup banner.
        return failed(NOT_ENABLED);
    }
    KeyStore::open(&config.user_keys_dir).map_err(|_| ToolError::Failed(NOT_ENABLED.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;
    use tps_cbor_core::cose::keygen::GenKeyKind;
    use tps_cbor_core::keystore::Overwrite;

    use super::*;
    use crate::config::UserKeyPolicy;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("cbor-mcp-keys-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir
    }

    /// A configuration whose every directory is under `dir`, so no test reaches a real one.
    fn config(dir: &Path, policy: UserKeyPolicy) -> Config {
        Config::resolve(
            Some(dir.join("agent-keys")),
            policy,
            Some(dir.join("artifacts")),
        )
        .expect("explicit directories always resolve")
        .with_user_keys_dir(Some(dir.join("user-keys")))
    }

    fn with_key(dir: &std::path::Path, alias: &str) {
        let mut store = KeyStore::open(dir).expect("a store");
        store
            .generate(alias, GenKeyKind::Ec2P256, "test", Overwrite::Replace)
            .expect("a generated key");
    }

    #[test]
    fn the_store_argument_defaults_to_the_agent_and_rejects_anything_else() {
        assert_eq!(requested(&json!({})).expect("default"), Store::Agent);
        assert_eq!(
            requested(&json!({"store": Value::Null})).expect("null is absent"),
            Store::Agent
        );
        assert_eq!(
            requested(&json!({"store": "user"})).expect("named"),
            Store::User
        );
        let error = requested(&json!({"store": "USER"})).expect_err("case matters");
        assert_eq!(error.code, crate::rpc::code::INVALID_PARAMS);
        assert!(error.message.contains("\"agent\""), "{}", error.message);
    }

    #[test]
    fn the_agent_store_is_its_own_to_read() {
        let dir = scratch("agent");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "mine");

        assert_eq!(
            candidates(&config, Store::Agent).expect("listable"),
            ["mine"]
        );
        assert!(
            !load(&config, Store::Agent, "mine")
                .expect("loadable")
                .is_empty()
        );

        // A miss here says what to do next and still does not repeat the alias: the rule is
        // unqualified, and an alias the caller guessed is an alias the reply need not confirm.
        match load(&config, Store::Agent, "customer-acme").expect_err("absent") {
            ToolError::Failed(message) => {
                assert!(
                    !message.contains("customer-acme"),
                    "the refusal echoed the alias: {message}"
                );
                assert!(message.contains("cbor-mcp key list"), "{message}");
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// The whole of the gate, in one test: a real key in a real store, invisible because the
    /// operator did not name it, and *not nameable* in the refusal either.
    #[test]
    fn a_key_the_operator_did_not_share_is_not_reachable_or_named() {
        let dir = scratch("hidden");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&dir.join("user-keys"), "customer-acme");

        assert!(
            candidates(&config, Store::User)
                .expect("no listing is not an error")
                .is_empty(),
            "a hidden store lists nothing"
        );

        let error = load(&config, Store::User, "customer-acme").expect_err("not enabled");
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("not enabled"), "{message}");
                assert!(
                    !message.contains("customer-acme"),
                    "the refusal named the alias it was refusing: {message}"
                );
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// An allowlisted alias works, and its siblings are still invisible -- including in the
    /// wording, which must not distinguish "you may not" from "it is not there".
    #[test]
    fn an_allowlisted_alias_is_usable_and_its_siblings_stay_hidden() {
        let dir = scratch("allowlist");
        let config = config(
            &dir,
            UserKeyPolicy::parse("allow:shared").expect("a policy"),
        );
        let user_keys = dir.join("user-keys");
        with_key(&user_keys, "shared");
        with_key(&user_keys, "customer-acme");

        assert_eq!(
            candidates(&config, Store::User).expect("listable"),
            ["shared"],
            "the allowlist is the whole of the listing"
        );
        assert!(
            !load(&config, Store::User, "shared")
                .expect("shared")
                .is_empty()
        );

        let refused = load(&config, Store::User, "customer-acme").expect_err("not shared");
        let absent = load(&config, Store::User, "never-existed").expect_err("not there");
        match (refused, absent) {
            (ToolError::Failed(a), ToolError::Failed(b)) => assert_eq!(
                a, b,
                "a sibling and a non-existent alias must be indistinguishable"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// `KeyStore::open` creates its directory. A hidden policy must not be the reason a key store
    /// appears on a machine that had none.
    #[test]
    fn a_hidden_policy_does_not_create_the_user_store_directory() {
        let dir = scratch("no-create");
        let config = config(&dir, UserKeyPolicy::Hidden);
        let user_keys = dir.join("user-keys");

        let _ = candidates(&config, Store::User);
        let _ = load(&config, Store::User, "anything");
        assert!(
            !user_keys.exists(),
            "the server invented a key store the operator never had"
        );
    }

    /// An alias that could escape the store is refused before any lookup, in either store.
    #[test]
    fn an_alias_that_could_become_a_path_is_refused_first() {
        let dir = scratch("escape");
        let config = config(
            &dir,
            UserKeyPolicy::parse("allow:shared").expect("a policy"),
        );
        for store in [Store::Agent, Store::User] {
            for alias in ["../keys/secret", "a/b", "a.cbor", ""] {
                let error = load(&config, store, alias).expect_err("not a usable alias");
                match error {
                    ToolError::Failed(message) => assert!(
                        message.contains("not a usable alias"),
                        "{store:?} {alias:?}: {message}"
                    ),
                    ToolError::Request(e) => panic!("{e:?}"),
                }
            }
        }
    }
}
