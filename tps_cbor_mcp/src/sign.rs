/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `cose_sign` and `cose_verify`: the two operations that must hold key material.
//!
//! They are tools rather than CLI calls for one reason. A CLI needs `--key <file>`, which means
//! handing the caller a path to a private key -- the exact disclosure the keystore gate exists to
//! prevent. Routed through here, the caller names an *alias*, the bytes are loaded as
//! [`Zeroizing`](zeroize::Zeroizing) inside `keys::load`, and nothing private crosses the protocol
//! boundary in either direction.
//!
//! # Why verification has its own trial loop
//!
//! `cose::artefact::identify` already trials a store and reports whether it matched by `kid` or by
//! verification, and it is used here for the case it fits: the agent's own store, with no AAD. It
//! cannot serve the other two cases, and neither limitation is a thing to work around locally in
//! `tps_cbor_core` without sign-off:
//!
//! * It calls `ops::verify`, with **no AAD**, so an AAD-bearing message always fails under it.
//! * It iterates the **whole** store with no alias filter, so pointing it at the operator's store
//!   could name a hidden alias in a reply -- the one thing this crate must never do.
//!
//! So those two cases get a loop over `keys::candidates`, which is allowlist-filtered by
//! construction. The cost is that such a run reports trial verification only, never a `kid` match,
//! and the reply says so rather than leaving the caller to assume the weaker evidence was all
//! there was.
//!
//! # Why a failed signature is not an error
//!
//! It is the answer. A negative verdict comes back as `isError: true` carrying what was checked
//! and against what, and releases no payload: returning the payload of a message whose signature
//! did not verify would hand the caller unauthenticated bytes it asked to have authenticated.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tps_cbor_core::cose::describe::{self, Body};
use tps_cbor_core::cose::{Artefact, Evidence, KeyIdentity, identify, ops, sniff};
use tps_cose::decode_cose_key;

use crate::config::Config;
use crate::keys::{self, Store};
use crate::reply::{ToolError, ToolOutcome, failed};
use crate::source;
use crate::tools::{CBOR_SOURCES, PAYLOAD_SOURCES, optional_str, require_str, resolve};

/// Largest artefact whose bytes are inlined in the reply as hex.
///
/// Hex is about one byte per token, so 512 bytes is roughly 1,000 tokens -- affordable for a
/// token, a small claims set or a test vector the caller wants to paste somewhere. Above it the
/// path is the answer, because the caller has a filesystem and the context window is the scarce
/// thing.
const MAX_INLINE_BYTES: usize = 512;

/// Sign a payload as COSE_Sign1.
pub fn sign(config: &Config, params: &Value) -> ToolOutcome {
    let payload = source::bytes(config, resolve(params, "payload", &PAYLOAD_SOURCES)?)?;
    let alias = require_str(params, "key")?;
    let store = keys::requested(params)?;
    let aad = aad(params)?;

    let key_bytes = keys::load(config, store, alias)?;
    let key = decode_cose_key(&key_bytes)
        .map_err(|e| ToolError::Failed(format!("`{alias}` is not a usable COSE_Key: {e}")))?;

    let message = ops::sign_with_aad(&payload, &key, &aad).map_err(|e| {
        // The interesting failures here are "no private half" and "this algorithm cannot sign",
        // both of which `UnsupportedSign` words for itself. Passed through rather than rephrased.
        ToolError::Failed(format!("cannot sign with `{alias}`: {e}"))
    })?;

    let path = write_artefact(config, alias, &message)?;

    let mut out = format!(
        "signed {} bytes of payload into a {}-byte COSE_Sign1 with `{alias}` from the {} store\n",
        payload.len(),
        message.len(),
        store.name()
    );
    if !aad.is_empty() {
        let _ = writeln!(
            out,
            "{} bytes of external AAD are covered by the signature but not carried in the \
             message: a verifier must be given the same bytes",
            aad.len()
        );
    }
    // From the message rather than from the key, because the header is what a verifier will read.
    if let Ok(described) = describe::describe(&message)
        && let Some(algorithm) = described.algorithm()
    {
        let _ = writeln!(out, "alg: {algorithm}");
    }
    let _ = writeln!(out, "written to {}", path.display());
    if message.len() <= MAX_INLINE_BYTES {
        let _ = writeln!(
            out,
            "hex: {}",
            tps_cbor_core::convert::to_hex(&message).replace(' ', "")
        );
    } else {
        let _ = writeln!(
            out,
            "the bytes are not inlined at this size; read the file, or pass the path to \
             cbor_inspect or cose_verify"
        );
    }
    Ok(out)
}

/// Verify a COSE_Sign1 and report the verdict.
pub fn verify(config: &Config, params: &Value) -> ToolOutcome {
    let bytes = source::cbor(config, resolve(params, "", &CBOR_SOURCES)?)?;
    let alias = optional_str(params, "key")?;
    let store = keys::requested(params)?;
    let aad = aad(params)?;

    match sniff(&bytes) {
        Some(Artefact::Sign1) => {}
        Some(other) => {
            return failed(format!(
                "this is a {}, which carries no signature to check; use cbor_inspect to read it",
                artefact_name(other)
            ));
        }
        None => return failed("this is not a COSE artefact, so there is nothing to verify"),
    }

    // Said before any verdict, because a detached payload means the signature covers bytes that
    // are not here and no answer is possible -- not that verification failed.
    if let Ok(described) = describe::describe(&bytes)
        && let Body::Sign1 {
            payload_len: None, ..
        } = described.body
    {
        return failed(
            "the payload is detached, so the bytes the signature covers are not in this message. \
             Verification needs an attached payload.",
        );
    }

    match alias {
        Some(alias) => one_key(config, store, alias, &bytes, &aad),
        None => trial(config, store, &bytes, &aad),
    }
}

/// Verify against the one key the caller named.
fn one_key(config: &Config, store: Store, alias: &str, bytes: &[u8], aad: &[u8]) -> ToolOutcome {
    let key_bytes = keys::load(config, store, alias)?;
    let key = decode_cose_key(&key_bytes)
        .map_err(|e| ToolError::Failed(format!("`{alias}` is not a usable COSE_Key: {e}")))?;

    match ops::verify_with_aad(bytes, &key, aad) {
        Ok(payload) => {
            let mut out = format!(
                "verified: yes, with `{alias}` from the {} store\n",
                store.name()
            );
            out.push_str(&message_summary(bytes, payload.len(), aad));
            Ok(out)
        }
        Err(_) => failed(format!(
            "verified: no. `{alias}` from the {} store did not sign these bytes{}. No payload is \
             released from a message whose signature did not verify.",
            store.name(),
            aad_caveat(aad)
        )),
    }
}

/// Verify against every key the policy allows, reporting which one matched.
fn trial(config: &Config, store: Store, bytes: &[u8], aad: &[u8]) -> ToolOutcome {
    // The one case `identify` fits: the agent's own store, where every alias is permitted, and no
    // AAD, which is all it can verify against. Worth using for the `kid` evidence it can report
    // and the local loop cannot.
    if store == Store::Agent && aad.is_empty() {
        let opened = keys::agent_store(config)?;
        match identify(bytes, &opened) {
            KeyIdentity::Known { alias, by } => {
                let payload_len = describe::describe(bytes)
                    .ok()
                    .and_then(|d| match d.body {
                        Body::Sign1 { payload_len, .. } => payload_len,
                        _ => None,
                    })
                    .unwrap_or(0);
                let mut out = format!(
                    "verified: yes, with `{alias}` from the agent store, identified by {}\n",
                    evidence(by)
                );
                out.push_str(&message_summary(bytes, payload_len, aad));
                return Ok(out);
            }
            KeyIdentity::Unknown | KeyIdentity::NotCose => {
                let count = opened.list().len();
                return failed(format!(
                    "verified: no. None of the {count} keys in the agent store signed these \
                     bytes. If the signer's key is the operator's, it has to be shared at launch \
                     with --user-keys=allow:<alias>; if the signature covers external AAD, pass \
                     the same `aad`."
                ));
            }
        }
    }

    let candidates = keys::candidates(config, store)?;
    if candidates.is_empty() {
        return failed(format!(
            "verified: no. There is no key available in the {} store to try.",
            store.name()
        ));
    }

    for alias in &candidates {
        let Ok(key_bytes) = keys::load(config, store, alias) else {
            continue;
        };
        let Ok(key) = decode_cose_key(&key_bytes) else {
            continue;
        };
        if let Ok(payload) = ops::verify_with_aad(bytes, &key, aad) {
            let mut out = format!(
                "verified: yes, with `{alias}` from the {} store, identified by trial \
                 verification\n",
                store.name()
            );
            if !aad.is_empty() {
                // Said because the evidence is weaker-sounding than it is: a kid match is an
                // unauthenticated assertion, a successful verification is proof.
                out.push_str(
                    "the key id header was not consulted: a trial that has to cover external AAD \
                     cannot use cose::artefact::identify, which verifies without it\n",
                );
            }
            out.push_str(&message_summary(bytes, payload.len(), aad));
            return Ok(out);
        }
    }

    // Deliberately no count for the user store: "none of the 3 keys" would say there are three.
    let scope = match store {
        Store::Agent => format!("none of the {} keys in the agent store", candidates.len()),
        Store::User => "no key the operator shared".to_owned(),
    };
    failed(format!(
        "verified: no. {scope} signed these bytes{}.",
        aad_caveat(aad)
    ))
}

/// What the message is, for a verdict that has already been decided.
fn message_summary(bytes: &[u8], payload_len: usize, aad: &[u8]) -> String {
    let mut out = String::new();
    if let Ok(described) = describe::describe(bytes) {
        if let Some(algorithm) = described.algorithm() {
            let _ = writeln!(out, "alg: {algorithm}");
        }
        if let Some(kid) = described.key_id_hex() {
            let _ = writeln!(out, "kid: {kid}");
        }
    }
    let _ = writeln!(
        out,
        "{payload_len}-byte payload, {} bytes of message",
        bytes.len()
    );
    if !aad.is_empty() {
        let _ = writeln!(out, "{} bytes of external AAD were covered", aad.len());
    }
    // The payload itself is not returned. A caller that wants it has the message and can decode
    // it; the verdict is what it asked for, and a verified payload inlined here would be a second
    // unbounded copy of the document.
    out.push_str("the payload is in the message; use cbor_inspect to read it\n");
    out
}

/// The sentence that keeps a wrong AAD from being read as a wrong key.
fn aad_caveat(aad: &[u8]) -> String {
    if aad.is_empty() {
        String::new()
    } else {
        format!(
            " under the {} bytes of AAD given. A wrong AAD and a wrong key are indistinguishable \
             here: the AAD is not carried in the message",
            aad.len()
        )
    }
}

fn evidence(by: Evidence) -> &'static str {
    match by {
        Evidence::Kid => {
            "its key id header, which is an unauthenticated assertion the signature then confirmed"
        }
        Evidence::TrialVerification => "trial verification",
    }
}

fn artefact_name(artefact: Artefact) -> &'static str {
    match artefact {
        Artefact::Key => "COSE_Key",
        Artefact::Sign1 => "COSE_Sign1",
        Artefact::Encrypt0 => "COSE_Encrypt0",
    }
}

/// The `aad` argument, as bytes.
fn aad(params: &Value) -> Result<Vec<u8>, ToolError> {
    match optional_str(params, "aad")? {
        None => Ok(Vec::new()),
        Some(hex) => source::hex(hex, "AAD"),
    }
}

/// Write a signed message into the session artefact directory.
fn write_artefact(config: &Config, alias: &str, message: &[u8]) -> Result<PathBuf, ToolError> {
    // On demand rather than at launch: a server whose caller never signs anything should not leave
    // a directory behind.
    if let Err(error) = std::fs::create_dir_all(&config.artefact_dir) {
        return failed(format!(
            "cannot create the artifact directory {}: {error}",
            config.artefact_dir.display()
        ));
    }
    let path = unique(&config.artefact_dir, alias);
    std::fs::write(&path, message)
        .map_err(|e| ToolError::Failed(format!("cannot write {}: {e}", path.display())))?;
    Ok(path)
}

/// A path in `dir` that does not exist yet.
///
/// Numbered rather than timestamped, so that a session's artefacts read in the order they were
/// made. `alias` is safe in a filename because it has already been through `validate_alias`.
fn unique(dir: &Path, alias: &str) -> PathBuf {
    for n in 1..10_000 {
        let candidate = dir.join(format!("{alias}-sign1-{n:04}.cbor"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{alias}-sign1-overflow.cbor"))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;
    use tps_cbor_core::cose::keygen::GenKeyKind;
    use tps_cbor_core::keystore::{KeyStore, Overwrite};

    use super::*;
    use crate::config::UserKeyPolicy;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("cbor-mcp-sign-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir
    }

    fn config(dir: &Path, policy: UserKeyPolicy) -> Config {
        Config::resolve(
            Some(dir.join("agent-keys")),
            policy,
            Some(dir.join("artifacts")),
        )
        .expect("explicit directories always resolve")
        .with_user_keys_dir(Some(dir.join("user-keys")))
    }

    fn with_key(dir: &Path, alias: &str, kind: GenKeyKind) {
        let mut store = KeyStore::open(dir).expect("a store");
        store
            .generate(alias, kind, "test", Overwrite::Replace)
            .expect("a generated key");
    }

    /// The path argument of a reply, so a test can feed one tool's output to the next.
    fn written(out: &str) -> String {
        out.lines()
            .find_map(|line| line.strip_prefix("written to "))
            .expect("a path in the reply")
            .to_owned()
    }

    #[test]
    fn a_payload_is_signed_and_the_result_verifies_against_the_same_alias() {
        let dir = scratch("roundtrip");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "es256", GenKeyKind::Ec2P256);

        let signed =
            sign(&config, &json!({ "payload_text": "hello", "key": "es256" })).expect("signable");
        assert!(signed.contains("alg: ES256"), "{signed}");
        assert!(
            signed.contains("hex: "),
            "a small message is inlined: {signed}"
        );

        let path = written(&signed);
        let out = verify(&config, &json!({ "path": path, "key": "es256" })).expect("verifiable");
        assert!(out.starts_with("verified: yes"), "{out}");
        assert!(out.contains("5-byte payload"), "{out}");
    }

    /// A signature that does not verify is an answer, and must release nothing.
    #[test]
    fn a_wrong_key_is_a_negative_verdict_and_releases_no_payload() {
        let dir = scratch("wrong-key");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "signer", GenKeyKind::Ec2P256);
        with_key(&config.agent_keys, "stranger", GenKeyKind::Ec2P256);

        let signed = sign(
            &config,
            &json!({ "payload_text": "secret-ish", "key": "signer" }),
        )
        .expect("signable");
        let path = written(&signed);

        match verify(&config, &json!({ "path": path, "key": "stranger" }))
            .expect_err("not the signer")
        {
            ToolError::Failed(message) => {
                assert!(message.starts_with("verified: no"), "{message}");
                assert!(
                    !message.contains("secret-ish"),
                    "the payload leaked out of a failed verification: {message}"
                );
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// With no alias, every permitted key is tried, and the reply says which matched and how.
    #[test]
    fn a_trial_names_the_key_that_matched_and_the_evidence_for_it() {
        let dir = scratch("trial");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "decoy", GenKeyKind::OkpEd25519);
        with_key(&config.agent_keys, "real", GenKeyKind::Ec2P256);

        let signed = sign(
            &config,
            &json!({ "payload_hex": "a1016162", "key": "real" }),
        )
        .expect("signable");
        let path = written(&signed);

        let out = verify(&config, &json!({ "path": path })).expect("verifiable");
        assert!(out.contains("`real`"), "{out}");
        assert!(
            out.contains("trial verification"),
            "ops::sign writes no kid, so this is always trial verification: {out}"
        );
    }

    /// AAD is covered by the signature but not carried, so it must be presented again -- and the
    /// reply has to say that a wrong AAD looks exactly like a wrong key.
    #[test]
    fn aad_must_be_presented_again_and_its_absence_is_explained() {
        let dir = scratch("aad");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "es256", GenKeyKind::Ec2P256);

        let signed = sign(
            &config,
            &json!({ "payload_text": "bound", "key": "es256", "aad": "deadbeef" }),
        )
        .expect("signable");
        assert!(signed.contains("4 bytes of external AAD"), "{signed}");
        let path = written(&signed);

        let with = verify(
            &config,
            &json!({ "path": path.clone(), "key": "es256", "aad": "deadbeef" }),
        )
        .expect("verifiable with the same AAD");
        assert!(with.starts_with("verified: yes"), "{with}");

        match verify(&config, &json!({ "path": path.clone(), "key": "es256" }))
            .expect_err("no AAD given")
        {
            ToolError::Failed(message) => assert!(message.starts_with("verified: no"), "{message}"),
            ToolError::Request(e) => panic!("{e:?}"),
        }

        // Valid hex of the same length, differing in one nibble: a *wrong* AAD rather than an
        // unparseable one, which is a different answer.
        match verify(
            &config,
            &json!({ "path": path, "key": "es256", "aad": "deadbeee" }),
        )
        .expect_err("wrong AAD")
        {
            ToolError::Failed(message) => {
                assert!(message.starts_with("verified: no"), "{message}");
                assert!(message.contains("indistinguishable"), "{message}");
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// A trial with AAD cannot go through `identify`, and must not silently verify without the
    /// AAD instead.
    #[test]
    fn a_trial_with_aad_uses_the_local_loop_and_says_the_kid_was_not_consulted() {
        let dir = scratch("trial-aad");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "es256", GenKeyKind::Ec2P256);

        let signed = sign(
            &config,
            &json!({ "payload_text": "bound", "key": "es256", "aad": "0102" }),
        )
        .expect("signable");
        let path = written(&signed);

        let out = verify(&config, &json!({ "path": path, "aad": "0102" })).expect("verifiable");
        assert!(out.contains("`es256`"), "{out}");
        assert!(out.contains("key id header was not consulted"), "{out}");
    }

    /// The user store's shape must not be reported even in a negative verdict.
    #[test]
    fn a_failed_trial_over_the_user_store_counts_nothing() {
        let dir = scratch("user-trial");
        let config = config(
            &dir,
            UserKeyPolicy::parse("allow:shared").expect("a policy"),
        );
        let user_keys = dir.join("user-keys");
        with_key(&user_keys, "shared", GenKeyKind::Ec2P256);
        with_key(&user_keys, "customer-acme", GenKeyKind::Ec2P256);
        with_key(&config.agent_keys, "mine", GenKeyKind::Ec2P256);

        let signed =
            sign(&config, &json!({ "payload_text": "x", "key": "mine" })).expect("signable");
        let path = written(&signed);

        match verify(&config, &json!({ "path": path, "store": "user" }))
            .expect_err("no user key signed it")
        {
            ToolError::Failed(message) => {
                assert!(message.starts_with("verified: no"), "{message}");
                assert!(!message.contains("customer-acme"), "{message}");
                assert!(
                    !message.contains('1') && !message.contains('2'),
                    "a count of the operator's keys is a disclosure: {message}"
                );
            }
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// A key with no private half cannot sign, and the reason must be the reason.
    #[test]
    fn a_public_only_key_cannot_sign_and_is_told_why() {
        let dir = scratch("public-only");
        let config = config(&dir, UserKeyPolicy::Hidden);
        let public = std::fs::read(format!(
            "{}/../tps_cose_tool/testdata/es256_public.cbor",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("a fixture");
        let mut store = KeyStore::open(&config.agent_keys).expect("a store");
        store
            .import("public", &public, "test", Overwrite::Replace)
            .expect("importable");

        match sign(&config, &json!({ "payload_text": "x", "key": "public" }))
            .expect_err("no private half")
        {
            ToolError::Failed(message) => assert!(
                message.to_lowercase().contains("private"),
                "the reason must be the reason: {message}"
            ),
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn something_that_is_not_a_signed_message_is_told_apart_from_a_bad_signature() {
        let dir = scratch("not-sign1");
        let config = config(&dir, UserKeyPolicy::Hidden);

        match verify(&config, &json!({ "hex": "a1016162" })).expect_err("not COSE") {
            ToolError::Failed(message) => assert!(message.contains("not a COSE"), "{message}"),
            ToolError::Request(e) => panic!("{e:?}"),
        }

        let key_path = format!(
            "{}/../tps_cose_tool/testdata/es256_public.cbor",
            env!("CARGO_MANIFEST_DIR")
        );
        match verify(&config, &json!({ "path": key_path })).expect_err("a key, not a message") {
            ToolError::Failed(message) => assert!(message.contains("COSE_Key"), "{message}"),
            ToolError::Request(e) => panic!("{e:?}"),
        }
    }

    /// Two signatures in one session must not overwrite one another.
    #[test]
    fn each_artefact_gets_its_own_file() {
        let dir = scratch("artefacts");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "es256", GenKeyKind::Ec2P256);

        let first = written(
            &sign(&config, &json!({ "payload_text": "a", "key": "es256" })).expect("signable"),
        );
        let second = written(
            &sign(&config, &json!({ "payload_text": "b", "key": "es256" })).expect("signable"),
        );
        assert_ne!(first, second);
        assert!(Path::new(&first).is_file() && Path::new(&second).is_file());
    }

    /// A large message is not inlined: hex is close to a token per byte.
    #[test]
    fn a_large_message_returns_a_path_rather_than_its_bytes() {
        let dir = scratch("large");
        let config = config(&dir, UserKeyPolicy::Hidden);
        with_key(&config.agent_keys, "es256", GenKeyKind::Ec2P256);

        let payload = "ab".repeat(MAX_INLINE_BYTES);
        let out =
            sign(&config, &json!({ "payload_hex": payload, "key": "es256" })).expect("signable");
        assert!(!out.contains("hex: "), "{out}");
        assert!(out.contains("not inlined at this size"), "{out}");
    }

    #[test]
    fn signing_requires_a_key_alias() {
        let dir = scratch("no-alias");
        let config = config(&dir, UserKeyPolicy::Hidden);
        match sign(&config, &json!({ "payload_text": "x" })).expect_err("no key") {
            ToolError::Request(e) => assert!(e.message.contains("`key`"), "{}", e.message),
            ToolError::Failed(m) => panic!("a missing argument became an answer: {m}"),
        }
    }
}
