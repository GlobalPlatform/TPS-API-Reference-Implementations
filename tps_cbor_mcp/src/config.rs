/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The policy fixed at launch: where the agent's keys live, which of the operator's keys the
//! agent may see, and where artifacts are written.
//!
//! All three are launch-time because **an MCP server cannot prompt the operator**. There are
//! exactly two gates available -- the policy in the client's server configuration, and the
//! client's own per-call permission prompt -- and this is the first of them. Nothing here can be
//! widened by a request.

use std::path::{Path, PathBuf};

use tps_cbor_core::keystore::validate_alias;
use tps_cbor_core::settings::default_config_dir;

/// Which of the operator's own keys the agent may use.
///
/// Default-deny, and *invisible* rather than merely refused: a non-allowlisted alias must not
/// appear in a listing, in a count, or in an error message. An alias can itself name a customer
/// or a product, so its existence is the secret, not just its bytes.
///
/// There is deliberately no `all`. An operator who wants the agent to have a key can name it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UserKeyPolicy {
    /// The user store is not listed, not usable, and not mentioned.
    #[default]
    Hidden,
    /// Exactly these aliases are visible and usable; every sibling stays hidden.
    Allow(Vec<String>),
}

impl UserKeyPolicy {
    /// Parse the `--user-keys` value: `allow:<alias>[,<alias>…]`.
    ///
    /// Aliases are checked here as well as at every operation, because a typo in an MCP client
    /// configuration is otherwise discovered as "key not found" in a transcript hours later, with
    /// the agent unable to tell a misconfigured allowlist from a missing key.
    /// [`validate_alias`] remains the authority; this is an early copy of the *call*, not of the
    /// rule.
    pub fn parse(value: &str) -> Result<Self, String> {
        let Some(list) = value.strip_prefix("allow:") else {
            return Err(format!(
                "expected `allow:<alias>[,<alias>…]`, got `{value}`; there is no `all`"
            ));
        };

        let mut aliases = Vec::new();
        for alias in list.split(',') {
            let alias = alias.trim();
            if alias.is_empty() {
                return Err("an empty alias in the allowlist".to_owned());
            }
            validate_alias(alias).map_err(|e| format!("`{alias}` is not a usable alias: {e}"))?;
            if !aliases.iter().any(|seen| seen == alias) {
                aliases.push(alias.to_owned());
            }
        }
        Ok(Self::Allow(aliases))
    }

    /// Whether `alias` may be used from the user store.
    pub fn permits(&self, alias: &str) -> bool {
        match self {
            Self::Hidden => false,
            Self::Allow(aliases) => aliases.iter().any(|allowed| allowed == alias),
        }
    }

    /// The permitted aliases, which is also everything that may be said about the user store.
    pub fn permitted(&self) -> &[String] {
        match self {
            Self::Hidden => &[],
            Self::Allow(aliases) => aliases,
        }
    }
}

/// Everything the server is allowed to do, decided before the first request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The agent's own key store, freely readable and writable by it.
    pub agent_keys: PathBuf,
    /// What the agent may take from the operator's key store.
    pub user_keys: UserKeyPolicy,
    /// Where the operator's own key store is, for the aliases [`Config::user_keys`] permits.
    pub user_keys_dir: PathBuf,
    /// Where signed and encrypted artifacts are written, for the operator to pick up.
    pub artefact_dir: PathBuf,
    /// The extracted IETF CDDL corpus `cddl_corpus_search` reads.
    pub corpus_dir: PathBuf,
}

impl Config {
    /// Resolve the configuration, filling in defaults for whatever was not given.
    ///
    /// Takes the overrides rather than a `clap` type so that the defaults can be tested without
    /// going through a command line, and so that the argument definitions stay in `main`.
    pub fn resolve(
        agent_keys: Option<PathBuf>,
        user_keys: UserKeyPolicy,
        artefact_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        let agent_keys = match agent_keys {
            Some(dir) => dir,
            None => default_agent_keys().ok_or_else(|| {
                "no configuration directory on this platform: pass --agent-keys".to_owned()
            })?,
        };

        Ok(Self {
            agent_keys,
            user_keys,
            user_keys_dir: default_user_keys().unwrap_or_default(),
            artefact_dir: artefact_dir.unwrap_or_else(default_artefact_dir),
            corpus_dir: PathBuf::from(DEFAULT_CORPUS_DIR),
        })
    }

    /// Override where the operator's key store is.
    ///
    /// Separate from [`Config::resolve`] because it is a correction, not a policy: the policy is
    /// *which aliases*, and this only says where to look for them. Needed because the default is
    /// `<config>/tps-cbor/keys` and an operator who moved their store with `keystore_dir` in
    /// `settings.toml` would otherwise get "no such key" for an alias they had allowlisted. This
    /// server does not read `settings.toml` -- the store's location is policy here, and policy
    /// comes from the command line.
    #[must_use]
    pub fn with_user_keys_dir(mut self, dir: Option<PathBuf>) -> Self {
        if let Some(dir) = dir {
            self.user_keys_dir = dir;
        }
        self
    }

    /// Override where the extracted IETF CDDL corpus is.
    #[must_use]
    pub fn with_corpus_dir(mut self, dir: Option<PathBuf>) -> Self {
        if let Some(dir) = dir {
            self.corpus_dir = dir;
        }
        self
    }

    /// Whether `path` is the operator's key store or anything inside it.
    ///
    /// Used to refuse a `path` operand, and to refuse an `--agent-keys` that points at the store.
    /// The alias gate decides which keys cross the boundary, and it would be worth nothing if a
    /// filename got round it: `<store>/<alias>.cbor` is a guessable name. A method rather than a
    /// free function because the store's location is [`Config::user_keys_dir`] -- checking the
    /// default would leave an operator who moved their store unprotected.
    ///
    /// Compared after canonicalising whatever exists, so `keys/../keys/x` is `keys/x`. An operand
    /// naming a file that does not exist is compared lexically, which still catches the guessable
    /// case.
    pub fn is_under_user_keys(&self, path: &Path) -> bool {
        let keys = self
            .user_keys_dir
            .canonicalize()
            .unwrap_or_else(|_| self.user_keys_dir.clone());
        if keys.as_os_str().is_empty() {
            return false;
        }
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        path.starts_with(&keys)
    }

    /// The policy, for the operator to read on stderr at startup.
    ///
    /// Worth printing even though nothing asks for it: the gate is only as good as the
    /// operator's knowledge of what it is set to, and an MCP server is started by a client, out
    /// of sight, from a configuration file edited weeks earlier.
    pub fn banner(&self) -> String {
        let user = match &self.user_keys {
            UserKeyPolicy::Hidden => "hidden (no --user-keys given)".to_owned(),
            UserKeyPolicy::Allow(aliases) => {
                format!("{} allowed: {}", aliases.len(), aliases.join(", "))
            }
        };
        format!(
            "cbor-mcp: agent keys {}\ncbor-mcp: user keys {}\ncbor-mcp: artifacts {}",
            self.agent_keys.display(),
            user,
            self.artefact_dir.display(),
        )
    }
}

/// The corpus directory inside this source tree, baked in at compile time.
///
/// A compile-time path and not a relative one, because an MCP server's working directory is
/// whatever its client happened to be started in -- usually the operator's project, sometimes
/// `/`. `--corpus-dir` is how an installed binary that is no longer beside its source tree finds
/// the corpus; `cddl_corpus_search` says so when the default is missing.
const DEFAULT_CORPUS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../tps_cddl/ietf_corpus");

/// `<config>/tps-cbor/agent-keys`, beside the operator's own `keys/` but never the same directory.
///
/// Separate directories rather than a shared store with a naming convention: a convention is
/// enforced by whoever remembers it, and the thing being separated is private key material.
fn default_agent_keys() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join("agent-keys"))
}

/// `<temp>/cbor-mcp/<pid>`.
///
/// Per process, so two concurrently configured clients cannot overwrite each other's artifacts,
/// and under the temporary directory, because an artifact is a thing the agent made for the
/// operator to look at, not a thing to keep.
fn default_artefact_dir() -> PathBuf {
    std::env::temp_dir()
        .join("cbor-mcp")
        .join(std::process::id().to_string())
}

/// `<config>/tps-cbor/keys`, the one expression for where the operator's store is by default.
fn default_user_keys() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join("keys"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_policy_permits_nothing_and_names_nothing() {
        let policy = UserKeyPolicy::default();
        assert_eq!(policy, UserKeyPolicy::Hidden);
        assert!(!policy.permits("anything"));
        assert!(policy.permitted().is_empty());
    }

    #[test]
    fn an_allowlist_permits_exactly_what_it_names() {
        let policy = UserKeyPolicy::parse("allow:es256-test,signing-ca").expect("a valid list");
        assert!(policy.permits("es256-test"));
        assert!(policy.permits("signing-ca"));
        assert!(!policy.permits("signing-c"), "no prefix matching");
        assert!(!policy.permits("signing-cab"), "no prefix matching");
        assert!(!policy.permits("ES256-TEST"), "aliases are case-sensitive");
        assert_eq!(policy.permitted(), ["es256-test", "signing-ca"]);
    }

    /// The one spelling an operator is most likely to try, and the one that would quietly undo
    /// the whole gate.
    #[test]
    fn there_is_no_all() {
        for value in ["all", "allow:*", "*", "allow", ""] {
            match UserKeyPolicy::parse(value) {
                Err(message) => assert!(
                    message.contains("there is no `all`") || message.contains("not a usable alias"),
                    "{value} was rejected for the wrong reason: {message}"
                ),
                Ok(policy) => {
                    panic!("{value} was accepted, permitting {:?}", policy.permitted())
                }
            }
        }
    }

    /// `validate_alias` is what stops an alias becoming a path, so the allowlist must not be a
    /// way round it.
    #[test]
    fn an_alias_that_could_escape_the_store_is_rejected_at_launch() {
        for alias in ["../keys/secret", "a/b", "a.cbor", "a b", "índex"] {
            let value = format!("allow:{alias}");
            assert!(
                UserKeyPolicy::parse(&value).is_err(),
                "{alias} was accepted"
            );
        }
    }

    #[test]
    fn whitespace_and_repetition_in_the_allowlist_are_tolerated() {
        let policy = UserKeyPolicy::parse("allow: a , b ,a").expect("a valid list");
        assert_eq!(policy.permitted(), ["a", "b"], "named twice is named once");
        assert!(
            UserKeyPolicy::parse("allow:a,,b").is_err(),
            "an empty entry"
        );
    }

    #[test]
    fn explicit_directories_are_used_as_given() {
        let config = Config::resolve(
            Some(PathBuf::from("/tmp/agent")),
            UserKeyPolicy::Hidden,
            Some(PathBuf::from("/tmp/out")),
        )
        .expect("resolvable");
        assert_eq!(config.agent_keys, Path::new("/tmp/agent"));
        assert_eq!(config.artefact_dir, Path::new("/tmp/out"));
    }

    /// The agent's store defaults beside the operator's, not inside it, and the artifact
    /// directory is per process.
    #[test]
    fn the_defaults_are_separate_from_the_user_store() {
        let config = Config::resolve(None, UserKeyPolicy::Hidden, None);
        let Ok(config) = config else {
            // No configuration directory on this platform; the error path is the behaviour.
            return;
        };
        assert!(config.agent_keys.ends_with("agent-keys"));
        assert!(!config.is_under_user_keys(&config.agent_keys));
        assert!(
            config
                .artefact_dir
                .ends_with(std::process::id().to_string())
        );
    }

    /// The refusal is about the store in force, not about the default: an operator who moved
    /// their store would otherwise have every key in it readable by path.
    #[test]
    fn a_path_inside_the_key_store_in_force_is_recognised() {
        let config = Config::resolve(
            Some(PathBuf::from("/tmp/agent")),
            UserKeyPolicy::Hidden,
            Some(PathBuf::from("/tmp/out")),
        )
        .expect("resolvable")
        .with_user_keys_dir(Some(PathBuf::from("/srv/elsewhere/keys")));

        assert!(config.is_under_user_keys(Path::new("/srv/elsewhere/keys")));
        assert!(config.is_under_user_keys(Path::new("/srv/elsewhere/keys/es256.cbor")));
        assert!(
            config.is_under_user_keys(Path::new("/srv/elsewhere/keys/../keys/es256.cbor")),
            "a lexical dodge is still the same file"
        );
        assert!(!config.is_under_user_keys(Path::new("/srv/elsewhere")));
        assert!(
            !config.is_under_user_keys(Path::new("/srv/elsewhere/keystore/es256.cbor")),
            "a sibling whose name starts the same way is not inside it"
        );
        assert!(!config.is_under_user_keys(Path::new("/tmp/agent/es256.cbor")));
    }

    #[test]
    fn the_corpus_default_is_a_compile_time_path_and_is_overridable() {
        let config = Config::resolve(
            Some(PathBuf::from("/tmp/agent")),
            UserKeyPolicy::Hidden,
            Some(PathBuf::from("/tmp/out")),
        )
        .expect("resolvable");
        assert!(
            config.corpus_dir.is_absolute(),
            "a server's working directory is its client's, so a relative default is no default"
        );
        assert!(config.corpus_dir.ends_with("ietf_corpus"));

        let moved = config.with_corpus_dir(Some(PathBuf::from("/opt/corpus")));
        assert_eq!(moved.corpus_dir, Path::new("/opt/corpus"));
    }

    #[test]
    fn the_banner_states_the_policy_without_naming_a_hidden_alias() {
        let hidden = Config::resolve(
            Some(PathBuf::from("/tmp/agent")),
            UserKeyPolicy::Hidden,
            Some(PathBuf::from("/tmp/out")),
        )
        .expect("resolvable");
        let banner = hidden.banner();
        assert!(banner.contains("hidden"), "{banner}");
        assert!(banner.contains("/tmp/agent"), "{banner}");
        assert!(banner.contains("/tmp/out"), "{banner}");

        let allowed = Config::resolve(
            Some(PathBuf::from("/tmp/agent")),
            UserKeyPolicy::parse("allow:x").expect("valid"),
            Some(PathBuf::from("/tmp/out")),
        )
        .expect("resolvable");
        assert!(allowed.banner().contains("1 allowed: x"));
    }
}
