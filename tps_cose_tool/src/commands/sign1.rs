/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `sign1 sign` and `sign1 verify`.

use std::path::PathBuf;

use serde_json::{Value, json};
use tps_cose::{
    Algorithm, CoseKey, Curve, Ec2Y, EdDsaPrivateKey, EdDsaPublicKey, Es256PrivateKey,
    Es256PublicKey, Payload, Sign1Builder, decode_sign1, verify_sign1_eddsa, verify_sign1_es256,
};

use crate::{
    Outcome,
    error::CliError,
    io::{decode_hex_arg, read_file, read_input, write_output},
    report::{deliver, emit, hex_json, path_json},
};

pub struct SignArgs {
    pub key: PathBuf,
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub aad: Option<String>,
}

pub struct VerifyArgs {
    pub key: PathBuf,
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub aad: Option<String>,
}

pub fn sign(args: SignArgs, json: bool) -> Result<Outcome, CliError> {
    let key_bytes = read_file(&args.key)?;
    let key = CoseKey::decode(&key_bytes).map_err(CliError::Cose)?;
    let payload = read_input(args.input.as_deref())?;
    let aad = decode_hex_arg(args.aad.as_deref())?;

    let payload_len = payload.len();
    let mut protected_buf = vec![0u8; 256];
    let mut sig_structure_buf = vec![0u8; payload_len + 512];
    let mut signature_buf = vec![0u8; 128];
    let mut out = vec![0u8; payload_len + 1024];

    // The algorithm is chosen by the key's type and curve, not by a flag, so the response
    // reports what was actually applied rather than echoing a request.
    let (n, algorithm) = match &key {
        CoseKey::Ec2(k) if k.curve == Curve::P256 => {
            let d =
                k.d.ok_or_else(|| CliError::msg("key has no private component"))?;
            let (x, y_bytes) = ec2_public_bytes(k)?;
            let priv_key = Es256PrivateKey { d, x, y: y_bytes };
            let n = Sign1Builder::new(&[], &[])
                .algorithm(Algorithm::Es256)
                .external_aad(&aad)
                .payload(Payload::Attached(payload.as_slice()))
                .sign_es256(
                    &priv_key,
                    &mut protected_buf,
                    &mut sig_structure_buf,
                    &mut signature_buf,
                    &mut out,
                )?;
            (n, "ES256")
        }
        CoseKey::Okp(k) if k.curve == Curve::Ed25519 => {
            let d =
                k.d.ok_or_else(|| CliError::msg("key has no private component"))?;
            let priv_key = EdDsaPrivateKey { d, x: k.x };
            let n = Sign1Builder::new(&[], &[])
                .algorithm(Algorithm::EdDsa)
                .external_aad(&aad)
                .payload(Payload::Attached(payload.as_slice()))
                .sign_eddsa(
                    &priv_key,
                    &mut protected_buf,
                    &mut sig_structure_buf,
                    &mut signature_buf,
                    &mut out,
                )?;
            (n, "EdDSA")
        }
        _ => return Err(CliError::msg("unsupported key type for sign1 sign")),
    };

    let message = &out[..n];
    if json {
        let cose_hex = deliver(args.output.as_deref(), message)?;
        emit(json!({
            "command": "sign1 sign",
            "ok": true,
            "algorithm": algorithm,
            "key": path_json(Some(&args.key)),
            "input": path_json(args.input.as_deref()),
            "output": path_json(args.output.as_deref()),
            "payload_bytes": payload_len,
            "bytes": message.len(),
            "cose_hex": cose_hex,
        }));
    } else {
        write_output(args.output.as_deref(), message)?;
    }
    Ok(Outcome::Done)
}

pub fn verify(args: VerifyArgs, json: bool) -> Result<Outcome, CliError> {
    let key_bytes = read_file(&args.key)?;
    let key = CoseKey::decode(&key_bytes).map_err(CliError::Cose)?;
    let input = read_input(args.input.as_deref())?;
    let aad = decode_hex_arg(args.aad.as_deref())?;

    let sign1 = decode_sign1(&input).map_err(CliError::Cose)?;
    let payload = sign1
        .payload
        .ok_or_else(|| CliError::msg("COSE_Sign1 has detached payload"))?;

    let sig_structure_buf_len = payload.len() + 512;
    let mut sig_structure_buf = vec![0u8; sig_structure_buf_len];

    let (authentic, algorithm) = match &key {
        CoseKey::Ec2(k) if k.curve == Curve::P256 => {
            let (x, y_bytes) = ec2_public_bytes(k)?;
            let pub_key = Es256PublicKey { x, y: y_bytes };
            let result = verify_sign1_es256(&sign1, &pub_key, &aad, None, &mut sig_structure_buf);
            (CliError::verdict(result)?.is_some(), "ES256")
        }
        CoseKey::Okp(k) if k.curve == Curve::Ed25519 => {
            let pub_key = EdDsaPublicKey { x: k.x };
            let result = verify_sign1_eddsa(&sign1, &pub_key, &aad, None, &mut sig_structure_buf);
            (CliError::verdict(result)?.is_some(), "EdDSA")
        }
        _ => return Err(CliError::msg("unsupported key type for sign1 verify")),
    };

    // Nothing below releases the payload unless `authentic`. An unverified payload is
    // attacker-controlled input with a signature field attached, and handing it over -- to a
    // file, to stdout, or into a JSON response a caller might read before it reads `valid` -- is
    // how a forgery gets acted on. So on a `false` verdict the three payload-bearing fields are
    // all `null`, and `output` is too, because no file was written.
    if json {
        let (payload_hex, payload_bytes, output) = if authentic {
            (
                deliver(args.output.as_deref(), payload)?,
                json!(payload.len()),
                path_json(args.output.as_deref()),
            )
        } else {
            (Value::Null, Value::Null, Value::Null)
        };
        emit(json!({
            "command": "sign1 verify",
            "ok": true,
            "valid": authentic,
            "algorithm": algorithm,
            "key": path_json(Some(&args.key)),
            "key_id": hex_json(sign1.protected.key_id),
            "input": path_json(args.input.as_deref()),
            "output": output,
            "payload_bytes": payload_bytes,
            "payload_hex": payload_hex,
        }));
    } else if authentic {
        eprintln!("Signature verified.");
        match args.output {
            Some(ref path) => write_output(Some(path.as_path()), payload)?,
            None => println!("{}", hex::encode(payload)),
        }
    } else {
        // Keeps the `error: ` prefix of every other stderr line, since the exit status is 1 and
        // a script watching stderr should still see a line here.
        eprintln!("error: signature verification failed");
    }

    if authentic {
        Ok(Outcome::Done)
    } else {
        Ok(Outcome::NotAuthentic)
    }
}

fn ec2_public_bytes<'a>(k: &'a tps_cose::Ec2Key<'a>) -> Result<(&'a [u8], &'a [u8]), CliError> {
    let y_bytes = match k.y {
        Some(Ec2Y::Bytes(b)) => b,
        _ => return Err(CliError::msg("EC2 key missing uncompressed y-coordinate")),
    };
    Ok((k.x, y_bytes))
}
