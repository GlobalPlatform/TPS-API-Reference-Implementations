/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! Saying what a COSE artefact *contains*, once [`sniff`] has said what it is.
//!
//! [`artefact`](super::artefact) answers "what is this?" and "which key made it?". This module
//! answers the third question a reader has: what are its headers, how big is its payload, and --
//! for a key -- what kind of key is it. All of that is already decodable through `tps_cose`, but
//! only as borrowed views with lifetimes tied to the input buffer and with `tps_cose`'s own types
//! in them. [`describe`] flattens one into owned, nameable fields that a UI row or a JSON object
//! can be built from without either frontend writing the match itself.
//!
//! # What this is not
//!
//! Not a replacement for looking at the bytes. [`tps_cose::ParsedHeaders`] recognises six header
//! labels and silently drops every other one, so a `crit` list, a `counter signature`, or any
//! private-use label is simply absent from [`Headers`]. [`Described::protected_edn`] is therefore
//! part of the answer rather than a convenience: it is the protected bucket rendered in full by
//! [`crate::convert::cbor_to_edn`], labels and all, and it is the only field here that cannot
//! mislead by omission.
//!
//! Not cryptography either. Nothing here verifies a signature or opens a ciphertext; a
//! [`Described`] says what a message *claims*, which for an unprotected header is an unauthenticated
//! claim. Use [`super::ops::verify`] for anything that has to be true.

use tps_cose::{Encrypt0, Sign1, decode_cose_key, decode_encrypt0, decode_sign1};

use crate::convert;
use crate::cose::{
    Artefact, CurveName, algorithm_name, key_curve, key_has_private, key_id, key_type_name,
    private_labels, sniff,
};
use crate::error::{CoreError, Result};

/// The recognised parameters of one header bucket.
///
/// Every field is `Option`, and a `None` means "not present *or* not recognised" -- see the module
/// note on [`tps_cose::ParsedHeaders`]'s six labels. A caller that needs certainty reads
/// [`Described::protected_edn`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    /// The algorithm's registry name, where this crate knows one for the identifier.
    pub algorithm: Option<String>,
    /// The algorithm's COSE registry identifier, which is what the header actually carries.
    ///
    /// Reported alongside the name rather than instead of it: an artefact from another tool may
    /// name an algorithm this crate has no name for, and the number is still the truth about the
    /// bytes.
    pub algorithm_id: Option<i64>,
    /// The key identifier at label 4, as hex.
    ///
    /// Hex because a `kid` is a byte string with no guarantee of being text -- RFC 9052 §3.1 calls
    /// it an opaque value. Every hex field here is [`convert::to_hex`]'s spelling, space-separated
    /// like `a1 01 26`, which is the crate's single spelling and the one [`convert::from_hex`]
    /// round-trips. Note that it is *not* the compact `h'a10126'` that EDN renders a byte string
    /// as, so a caller matching one against the other has to say which it means.
    pub key_id_hex: Option<String>,
    /// The initialization vector at label 5, as hex.
    pub iv_hex: Option<String>,
    /// The partial initialization vector at label 6, as hex.
    pub partial_iv_hex: Option<String>,
    /// The content type at label 3, as a MIME string or a decimal CoAP Content-Format number.
    pub content_type: Option<String>,
}

impl Headers {
    /// Whether this bucket contributed anything recognised.
    ///
    /// A COSE_Sign1's unprotected bucket is routinely an empty map, and a UI showing an empty
    /// section for it is noise.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What a COSE_Key holds, excluding the secret part.
///
/// Deliberately has no field for the private scalar. [`super::key_private`] exists for the caller
/// that has decided to reveal it; nothing should get it by accident from a describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDetail {
    /// `EC2`, `OKP` or `Symmetric`, as the key store records it.
    pub key_type: String,
    /// The curve's name, for an EC2 or OKP key.
    pub curve: Option<String>,
    /// The algorithm's registry name, from the key's own `alg` parameter.
    pub algorithm: Option<String>,
    /// The key's `alg` parameter, as the registry identifier.
    pub algorithm_id: Option<i64>,
    /// The key identifier at label 2, as hex.
    pub key_id_hex: Option<String>,
    /// Whether the key carries private material, and so can sign or decrypt.
    pub has_private: bool,
}

/// What [`describe`] found, by artefact kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// A COSE_Sign1.
    Sign1 {
        /// Length of the attached payload, or `None` when the payload is detached.
        ///
        /// `None` matters: [`super::ops::verify`] cannot verify a detached payload
        /// (`tps_cose/src/sign1.rs`), so a caller seeing this knows why a verify will refuse.
        payload_len: Option<usize>,
        /// Length of the signature.
        signature_len: usize,
    },
    /// A COSE_Encrypt0.
    Encrypt0 {
        /// Length of the attached ciphertext, or `None` when it is detached.
        ciphertext_len: Option<usize>,
    },
    /// A COSE_Key.
    Key(KeyDetail),
}

/// A COSE artefact's contents, flattened into owned fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    /// Which artefact this is, as [`sniff`] reports it.
    pub artefact: Artefact,
    /// Total size of the encoded artefact.
    pub total_len: usize,
    /// The recognised protected header parameters. Always empty for a [`Artefact::Key`], which has
    /// no header buckets.
    pub protected: Headers,
    /// The recognised unprotected header parameters.
    pub unprotected: Headers,
    /// The protected bucket rendered as EDN in full, including labels [`Headers`] drops.
    ///
    /// `None` for a key, and for the empty protected bucket that RFC 9052 §3 encodes as a
    /// zero-length byte string rather than as an encoded empty map -- there is no CBOR there to
    /// render.
    pub protected_edn: Option<String>,
    /// The kind-specific detail.
    pub body: Body,
}

impl Described {
    /// The algorithm in force, preferring the protected bucket.
    ///
    /// Protected first because that is the bucket the signature or the AEAD tag covers; an
    /// unprotected `alg` disagreeing with it is an attacker's edit, not a fact.
    pub fn algorithm(&self) -> Option<&str> {
        self.protected
            .algorithm
            .as_deref()
            .or(self.unprotected.algorithm.as_deref())
    }

    /// The key identifier in force, preferring the protected bucket, as hex.
    pub fn key_id_hex(&self) -> Option<&str> {
        self.protected
            .key_id_hex
            .as_deref()
            .or(self.unprotected.key_id_hex.as_deref())
    }
}

/// Describe the COSE artefact in `bytes`.
///
/// # Errors
///
/// [`CoreError::Cose`] when `bytes` is not a COSE artefact at all. Use [`sniff`] first where "not
/// COSE" is an ordinary answer rather than a failure.
pub fn describe(bytes: &[u8]) -> Result<Described> {
    match sniff(bytes) {
        Some(Artefact::Sign1) => describe_sign1(bytes),
        Some(Artefact::Encrypt0) => describe_encrypt0(bytes),
        Some(Artefact::Key) => describe_key(bytes),
        None => Err(CoreError::Cose(tps_cose::CoseError::Decode)),
    }
}

/// The map labels to withhold when rendering `bytes` as a structure.
///
/// Pass to [`crate::outline::outline`]'s `redact` argument. Non-empty only for a COSE_Key, and
/// keyed on its key type by [`private_labels`] -- label -1 is a Symmetric key's secret `k` and an
/// EC2 key's public `crv`, so there is no one safe constant.
///
/// A key that fails to decode gets the EC2/OKP set, because the alternative on an undecodable
/// candidate is to withhold nothing.
pub fn redact_labels(bytes: &[u8]) -> &'static [i64] {
    if sniff(bytes) != Some(Artefact::Key) {
        return &[];
    }
    match decode_cose_key(bytes) {
        Ok(key) => private_labels(&key),
        Err(_) => &[-4],
    }
}

fn describe_sign1(bytes: &[u8]) -> Result<Described> {
    let Sign1 {
        protected_serialized,
        protected,
        unprotected,
        payload,
        signature,
    } = decode_sign1(bytes).map_err(CoreError::Cose)?;

    Ok(Described {
        artefact: Artefact::Sign1,
        total_len: bytes.len(),
        protected: headers(&protected),
        unprotected: headers(&unprotected),
        protected_edn: protected_edn(protected_serialized),
        body: Body::Sign1 {
            payload_len: payload.map(<[u8]>::len),
            signature_len: signature.len(),
        },
    })
}

fn describe_encrypt0(bytes: &[u8]) -> Result<Described> {
    let Encrypt0 {
        protected_serialized,
        protected,
        unprotected,
        ciphertext,
    } = decode_encrypt0(bytes).map_err(CoreError::Cose)?;

    Ok(Described {
        artefact: Artefact::Encrypt0,
        total_len: bytes.len(),
        protected: headers(&protected),
        unprotected: headers(&unprotected),
        protected_edn: protected_edn(protected_serialized),
        body: Body::Encrypt0 {
            ciphertext_len: ciphertext.map(<[u8]>::len),
        },
    })
}

fn describe_key(bytes: &[u8]) -> Result<Described> {
    let key = decode_cose_key(bytes).map_err(CoreError::Cose)?;
    let algorithm_id = key_algorithm(&key);

    Ok(Described {
        artefact: Artefact::Key,
        total_len: bytes.len(),
        protected: Headers::default(),
        unprotected: Headers::default(),
        protected_edn: None,
        body: Body::Key(KeyDetail {
            key_type: key_type_name(&key).to_owned(),
            curve: key_curve(&key).map(|curve| CurveName(curve).to_string()),
            algorithm: algorithm_id.and_then(algorithm_name).map(str::to_owned),
            algorithm_id,
            key_id_hex: key_id(&key).map(convert::to_hex),
            has_private: key_has_private(&key),
        }),
    })
}

/// The `alg` parameter of a key, as a registry identifier.
///
/// `tps_cose::CoseKey` is an enum over three key types with no shared accessor for
/// [`tps_cose::KeyCommon`], the same reason [`key_id`] exists. Unlike a header's `alg`, a key's is
/// already the raw `i64` -- `KeyCommon` keeps the registry value rather than parsing it into an
/// `Algorithm`, which is what lets a key store hold a P-384 key this crate cannot sign with.
fn key_algorithm(key: &tps_cose::CoseKey<'_>) -> Option<i64> {
    match key {
        tps_cose::CoseKey::Ec2(k) => k.common.algorithm,
        tps_cose::CoseKey::Okp(k) => k.common.algorithm,
        tps_cose::CoseKey::Symmetric(k) => k.common.algorithm,
    }
}

/// Flatten one header bucket.
fn headers(parsed: &tps_cose::ParsedHeaders<'_>) -> Headers {
    // A bucket carries at most one `alg`, parsed into whichever of the two typed fields matched.
    let algorithm_id = parsed
        .algorithm
        .map(|alg| alg.to_i64())
        .or_else(|| parsed.encrypt_algorithm.map(|alg| alg.to_i64()));

    Headers {
        algorithm: algorithm_id.and_then(algorithm_name).map(str::to_owned),
        algorithm_id,
        key_id_hex: parsed.key_id.map(convert::to_hex),
        iv_hex: parsed.iv.map(convert::to_hex),
        partial_iv_hex: parsed.partial_iv.map(convert::to_hex),
        content_type: parsed.content_type.map(|ct| match ct {
            tps_cose::ContentType::Text(text) => text.to_owned(),
            tps_cose::ContentType::Uint(value) => value.to_string(),
        }),
    }
}

/// Render the protected bucket as EDN, or `None` when there is nothing to render.
///
/// RFC 9052 §3 encodes an empty protected bucket as a zero-length `bstr`, not as an encoded empty
/// map, so the common case here really is "no CBOR at all". A bucket that is non-empty but
/// undecodable also yields `None` rather than an error: the message as a whole decoded, so refusing
/// to describe it over an unrenderable header would be the wrong trade.
fn protected_edn(serialized: &[u8]) -> Option<String> {
    if serialized.is_empty() {
        return None;
    }
    convert::cbor_to_edn(serialized).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cose::keygen::{GenKeyKind, generate_cose_key};
    use crate::cose::ops;
    use crate::outline::{Budget, REDACTED, outline};
    use std::path::{Path, PathBuf};
    use tps_cose::{CoseKey, EncryptAlgorithm, SymmetricKey};

    const PAYLOAD: &[u8] = &[0xa1, 0x01, 0x63, 0x61, 0x62, 0x63];

    /// Compact hex, as EDN spells a byte string inside `h'...'`.
    ///
    /// Not [`convert::to_hex`], which separates bytes with spaces for the clipboard. A test
    /// searching rendered EDN for some bytes has to use EDN's spelling, and saying so here is
    /// better than a silently-passing `!contains` that was never going to match anything.
    fn edn_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn examples() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("examples")
    }

    /// The plan's step-1 criterion: a real signed artefact's headers come back round.
    #[test]
    fn a_signed_example_reports_its_headers_and_sizes() {
        let bytes = std::fs::read(examples().join("flat_tee_claims_signed.cbor")).expect("read");
        let described = describe(&bytes).expect("describe");

        assert_eq!(described.artefact, Artefact::Sign1);
        assert_eq!(described.total_len, bytes.len());
        assert_eq!(described.algorithm(), Some("ES256"));
        assert_eq!(described.protected.algorithm_id, Some(-7));

        let Body::Sign1 {
            payload_len,
            signature_len,
        } = described.body
        else {
            panic!("a Sign1 describes as one");
        };
        assert_eq!(signature_len, 64, "an ES256 signature is r||s over P-256");
        let payload_len = payload_len.expect("the example has an attached payload");
        assert!(payload_len > 0 && payload_len < bytes.len());

        // The full protected bucket, not just the labels `ParsedHeaders` recognises.
        let edn = described
            .protected_edn
            .expect("a non-empty protected bucket");
        assert!(
            edn.contains("-7"),
            "the alg identifier is in the EDN: {edn}"
        );
    }

    #[test]
    fn a_freshly_signed_message_has_an_empty_unprotected_bucket() {
        let key_bytes = generate_cose_key(GenKeyKind::Ec2P256).expect("generate");
        let key = decode_cose_key(&key_bytes).expect("decode");
        let signed = ops::sign(PAYLOAD, &key).expect("sign");
        let described = describe(&signed).expect("describe");

        assert!(described.unprotected.is_empty());
        assert!(!described.protected.is_empty());
        // `ops::sign` writes no kid, which is why `artefact::identify` needs its second pass.
        assert_eq!(described.key_id_hex(), None);
    }

    #[test]
    fn an_encrypted_message_reports_its_iv_and_ciphertext() {
        let k = [3u8; 16];
        let key = CoseKey::Symmetric(SymmetricKey::new(&k));
        let sealed = ops::encrypt(PAYLOAD, &key, EncryptAlgorithm::A128Gcm).expect("encrypt");
        let described = describe(&sealed).expect("describe");

        assert_eq!(described.artefact, Artefact::Encrypt0);
        assert_eq!(described.algorithm(), Some("A128GCM"));
        let iv = described
            .protected
            .iv_hex
            .or(described.unprotected.iv_hex)
            .expect("an Encrypt0 must carry a nonce");
        // 12 bytes in `to_hex`'s space-separated spelling: 24 digits and 11 separators.
        assert_eq!(iv.len(), 35, "a 12-byte GCM nonce as hex");

        let Body::Encrypt0 { ciphertext_len } = described.body else {
            panic!("an Encrypt0 describes as one");
        };
        let ciphertext_len = ciphertext_len.expect("attached");
        assert_eq!(
            ciphertext_len,
            PAYLOAD.len() + 16,
            "plaintext plus the GCM tag"
        );
    }

    #[test]
    fn a_key_describes_without_its_private_part() {
        let bytes = generate_cose_key(GenKeyKind::Ec2P256).expect("generate");
        let described = describe(&bytes).expect("describe");

        assert_eq!(described.artefact, Artefact::Key);
        assert_eq!(described.protected_edn, None, "a key has no header buckets");

        let Body::Key(detail) = &described.body else {
            panic!("a key describes as one");
        };
        assert_eq!(detail.key_type, "EC2");
        assert_eq!(detail.curve.as_deref(), Some("P-256"));
        assert!(detail.has_private);

        // The private scalar must not have leaked into the description through any field, in
        // either hex spelling the crate uses.
        let key = decode_cose_key(&bytes).expect("decode");
        let d = crate::cose::key_private(&key).expect("d");
        let rendered = format!("{described:?}");
        for spelling in [convert::to_hex(d), edn_hex(d)] {
            assert!(
                !rendered.contains(&spelling),
                "the private scalar is in the description"
            );
        }
    }

    #[test]
    fn a_symmetric_key_describes_without_its_material() {
        let k = [7u8; 16];
        let mut buf = [0u8; 64];
        let n = CoseKey::Symmetric(SymmetricKey::new(&k))
            .encode(&mut buf)
            .expect("encode");
        let described = describe(&buf[..n]).expect("describe");

        let Body::Key(detail) = &described.body else {
            panic!("a key describes as one");
        };
        assert_eq!(detail.key_type, "Symmetric");
        assert_eq!(detail.curve, None);
        assert!(detail.has_private, "a symmetric key is entirely secret");

        let rendered = format!("{described:?}");
        for spelling in [convert::to_hex(&k), edn_hex(&k)] {
            assert!(
                !rendered.contains(&spelling),
                "the key is in the description"
            );
        }
    }

    /// The whole point of keying the label set on the key type: `-1` is the secret on a Symmetric
    /// key and the public curve on an EC2, so one constant cannot serve both.
    #[test]
    fn the_redaction_labels_follow_the_key_type() {
        let ec2 = generate_cose_key(GenKeyKind::Ec2P256).expect("generate");
        assert_eq!(redact_labels(&ec2), &[-4]);

        let okp = generate_cose_key(GenKeyKind::OkpEd25519).expect("generate");
        assert_eq!(redact_labels(&okp), &[-4]);

        let k = [7u8; 16];
        let mut buf = [0u8; 64];
        let n = CoseKey::Symmetric(SymmetricKey::new(&k))
            .encode(&mut buf)
            .expect("encode");
        assert_eq!(redact_labels(&buf[..n]), &[-1]);

        // Not a key, so nothing to withhold -- a Sign1's labels mean something else entirely.
        let key = decode_cose_key(&ec2).expect("decode");
        let signed = ops::sign(PAYLOAD, &key).expect("sign");
        assert_eq!(redact_labels(&signed), &[] as &[i64]);
        assert_eq!(redact_labels(PAYLOAD), &[] as &[i64]);
    }

    /// The two halves together: the labels from here, applied by [`crate::outline`], keep the
    /// private scalar out of a structural view of the key.
    #[test]
    fn redaction_keeps_the_private_scalar_out_of_an_outline() {
        for kind in [GenKeyKind::Ec2P256, GenKeyKind::OkpEd25519] {
            let bytes = generate_cose_key(kind).expect("generate");
            let key = decode_cose_key(&bytes).expect("decode");
            let secret = edn_hex(crate::cose::key_private(&key).expect("d"));

            let bare = outline(&bytes, &Budget::UNBOUNDED, None, &[])
                .expect("outline")
                .render();
            assert!(
                bare.contains(&secret),
                "{kind:?}: without redaction the scalar really is there, \
                 so the test below is meaningful"
            );

            let guarded = outline(&bytes, &Budget::UNBOUNDED, None, redact_labels(&bytes))
                .expect("outline")
                .render();
            assert!(!guarded.contains(&secret), "{kind:?}: the scalar leaked");
            assert!(guarded.contains(REDACTED), "{kind:?}: and it is declared");
        }
    }

    #[test]
    fn redaction_keeps_a_symmetric_key_out_of_an_outline() {
        let k = [0xabu8; 16];
        let mut buf = [0u8; 64];
        let n = CoseKey::Symmetric(SymmetricKey::new(&k))
            .encode(&mut buf)
            .expect("encode");
        let bytes = &buf[..n];

        let bare = outline(bytes, &Budget::UNBOUNDED, None, &[])
            .expect("outline")
            .render();
        assert!(
            bare.contains(&edn_hex(&k)),
            "the key really is there unguarded"
        );

        let guarded = outline(bytes, &Budget::UNBOUNDED, None, redact_labels(bytes))
            .expect("outline")
            .render();
        assert!(!guarded.contains(&edn_hex(&k)));
        assert!(guarded.contains(REDACTED));
    }

    #[test]
    fn an_ordinary_document_is_not_describable() {
        assert!(describe(PAYLOAD).is_err());
        let bytes = std::fs::read(examples().join("trace_demo_good.cbor")).expect("read");
        assert!(describe(&bytes).is_err());
    }
}
