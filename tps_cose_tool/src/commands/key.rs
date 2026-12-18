/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `key info`.

use std::path::PathBuf;

use serde_json::{Value, json};
use tps_cose::{CoseKey, Curve, KeyType};

use crate::{
    Outcome,
    error::CliError,
    io::read_file,
    report::{emit, hex_json, path_json},
};

pub struct InfoArgs {
    pub key: PathBuf,
}

pub fn info(args: InfoArgs, json: bool) -> Result<Outcome, CliError> {
    let key_bytes = read_file(&args.key)?;
    let key = CoseKey::decode(&key_bytes).map_err(CliError::Cose)?;

    if json {
        emit(info_json(&args.key, &key));
        return Ok(Outcome::Done);
    }

    match key {
        CoseKey::Ec2(k) => {
            println!("Key type:  EC2 ({})", KeyType::Ec2.to_i64());
            println!("Curve:     {}", curve_name(k.curve));
            print_common(k.common.key_id, k.common.algorithm);
            println!("Has private key (d): {}", k.d.is_some());
        }
        CoseKey::Okp(k) => {
            println!("Key type:  OKP ({})", KeyType::Okp.to_i64());
            println!("Curve:     {}", curve_name(k.curve));
            print_common(k.common.key_id, k.common.algorithm);
            println!("Has private key (d): {}", k.d.is_some());
        }
        CoseKey::Symmetric(k) => {
            println!("Key type:  Symmetric ({})", KeyType::Symmetric.to_i64());
            println!("Key length: {} bytes", k.k.len());
            print_common(k.common.key_id, k.common.algorithm);
        }
    }
    Ok(Outcome::Done)
}

/// One fixed set of keys for all three key types, with `null` where a field does not apply.
///
/// The prose output above prints a *variable* number of lines -- `Algorithm:` only when the key
/// carries one, `Has private key (d)` not at all for a symmetric key, `Key length:` only for one.
/// A caller cannot write a reader against that without re-deriving the rule per key type, so the
/// response names every field every time and says `null` rather than omitting it.
fn info_json(path: &std::path::Path, key: &CoseKey<'_>) -> Value {
    let (key_type, key_type_label, curve, common, has_private_key, key_bytes) = match key {
        CoseKey::Ec2(k) => (
            "EC2",
            KeyType::Ec2.to_i64(),
            Some(k.curve),
            &k.common,
            json!(k.d.is_some()),
            Value::Null,
        ),
        CoseKey::Okp(k) => (
            "OKP",
            KeyType::Okp.to_i64(),
            Some(k.curve),
            &k.common,
            json!(k.d.is_some()),
            Value::Null,
        ),
        // `true` because a symmetric key *is* secret material: `k` is the whole key, there is no
        // public half, and a caller asking this question is asking whether the file is safe to
        // hand on. The prose output's silence here is the thing being corrected, not copied.
        CoseKey::Symmetric(k) => (
            "Symmetric",
            KeyType::Symmetric.to_i64(),
            None,
            &k.common,
            json!(true),
            json!(k.k.len()),
        ),
    };

    json!({
        "command": "key info",
        "ok": true,
        "key": path_json(Some(path)),
        "key_type": key_type,
        "key_type_label": key_type_label,
        // The name where there is a registered one, and the label always. An unregistered curve
        // reports `curve: null` with its label intact, rather than the prose path's
        // "unknown (7)" -- a caller should not have to parse a sentence to recover an integer.
        "curve": curve.and_then(curve_label_name).map(Value::from).unwrap_or(Value::Null),
        "curve_label": curve.map(|c| json!(c.to_i64())).unwrap_or(Value::Null),
        "key_id": hex_json(common.key_id),
        "algorithm": common.algorithm.map(|a| json!(a)).unwrap_or(Value::Null),
        "has_private_key": has_private_key,
        "key_bytes": key_bytes,
    })
}

/// The registered name of `c`, or `None` for a curve this build does not know.
fn curve_label_name(c: Curve) -> Option<&'static str> {
    match c {
        Curve::P256 => Some("P-256"),
        Curve::P384 => Some("P-384"),
        Curve::P521 => Some("P-521"),
        Curve::X25519 => Some("X25519"),
        Curve::X448 => Some("X448"),
        Curve::Ed25519 => Some("Ed25519"),
        Curve::Ed448 => Some("Ed448"),
        Curve::Other(_) => None,
    }
}

fn curve_name(c: Curve) -> String {
    match curve_label_name(c) {
        Some(name) => name.to_owned(),
        None => format!("unknown ({})", c.to_i64()),
    }
}

fn print_common(key_id: Option<&[u8]>, algorithm: Option<i64>) {
    if let Some(kid) = key_id {
        println!("Key ID:    {}", hex::encode(kid));
    } else {
        println!("Key ID:    (none)");
    }
    if let Some(alg) = algorithm {
        println!("Algorithm: {alg}");
    }
}
