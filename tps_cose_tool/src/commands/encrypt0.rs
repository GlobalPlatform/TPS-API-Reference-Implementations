/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! `encrypt0 encrypt` and `encrypt0 decrypt`.

use std::path::PathBuf;

use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use tps_cose::{
    CoseKey, Encrypt0Builder, EncryptAlgorithm, Payload, decode_encrypt0,
    decrypt_encrypt0_with_cose_key,
};

use crate::{
    Outcome,
    error::CliError,
    io::{decode_hex_arg, read_file, read_input, write_output},
    report::{deliver, emit, path_json},
};

pub struct EncryptArgs {
    pub key: PathBuf,
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub alg: Option<String>,
    pub nonce: Option<String>,
    pub aad: Option<String>,
}

pub struct DecryptArgs {
    pub key: PathBuf,
    pub input: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub aad: Option<String>,
}

fn parse_alg(s: &str) -> Result<EncryptAlgorithm, CliError> {
    match s {
        "a128gcm" => Ok(EncryptAlgorithm::A128Gcm),
        "a128ccm-16-64-128" => Ok(EncryptAlgorithm::AesCcm16_64_128),
        "a128ccm-16-64-256" => Ok(EncryptAlgorithm::AesCcm16_64_256),
        "a128ccm-64-64-128" => Ok(EncryptAlgorithm::AesCcm64_64_128),
        "a128ccm-64-64-256" => Ok(EncryptAlgorithm::AesCcm64_64_256),
        "a128ccm-16-128-128" => Ok(EncryptAlgorithm::AesCcm16_128_128),
        "a128ccm-16-128-256" => Ok(EncryptAlgorithm::AesCcm16_128_256),
        "a128ccm-64-128-128" => Ok(EncryptAlgorithm::AesCcm64_128_128),
        "a128ccm-64-128-256" => Ok(EncryptAlgorithm::AesCcm64_128_256),
        _ => Err(CliError::msg(format!("unknown algorithm: {s}"))),
    }
}

/// The inverse of [`parse_alg`]: the spelling `--alg` accepts, for a response to report back.
///
/// Deliberately not the COSE registry name or the numeric label. A caller that reads `a128gcm`
/// out of one response can put it straight into the next command, which it could not do with
/// either of the alternatives.
fn alg_name(alg: EncryptAlgorithm) -> &'static str {
    match alg {
        EncryptAlgorithm::A128Gcm => "a128gcm",
        EncryptAlgorithm::AesCcm16_64_128 => "a128ccm-16-64-128",
        EncryptAlgorithm::AesCcm16_64_256 => "a128ccm-16-64-256",
        EncryptAlgorithm::AesCcm64_64_128 => "a128ccm-64-64-128",
        EncryptAlgorithm::AesCcm64_64_256 => "a128ccm-64-64-256",
        EncryptAlgorithm::AesCcm16_128_128 => "a128ccm-16-128-128",
        EncryptAlgorithm::AesCcm16_128_256 => "a128ccm-16-128-256",
        EncryptAlgorithm::AesCcm64_128_128 => "a128ccm-64-128-128",
        EncryptAlgorithm::AesCcm64_128_256 => "a128ccm-64-128-256",
    }
}

fn nonce_len(alg: EncryptAlgorithm) -> usize {
    match alg {
        EncryptAlgorithm::A128Gcm => 12,
        EncryptAlgorithm::AesCcm16_64_128
        | EncryptAlgorithm::AesCcm16_64_256
        | EncryptAlgorithm::AesCcm16_128_128
        | EncryptAlgorithm::AesCcm16_128_256 => 13,
        EncryptAlgorithm::AesCcm64_64_128
        | EncryptAlgorithm::AesCcm64_64_256
        | EncryptAlgorithm::AesCcm64_128_128
        | EncryptAlgorithm::AesCcm64_128_256 => 7,
    }
}

pub fn encrypt(args: EncryptArgs, json: bool) -> Result<Outcome, CliError> {
    let key_bytes = read_file(&args.key)?;
    let key = CoseKey::decode(&key_bytes).map_err(CliError::Cose)?;
    let plaintext = read_input(args.input.as_deref())?;
    let aad = decode_hex_arg(args.aad.as_deref())?;
    let alg = args
        .alg
        .as_deref()
        .map(parse_alg)
        .transpose()?
        .unwrap_or(EncryptAlgorithm::A128Gcm);

    let nonce = if let Some(hex) = args.nonce.as_deref() {
        hex::decode(hex)?
    } else {
        let mut buf = vec![0u8; nonce_len(alg)];
        SystemRandom::new()
            .fill(&mut buf)
            .map_err(|_| CliError::internal("failed to generate random nonce"))?;
        buf
    };

    let pt_len = plaintext.len();
    let mut protected_buf = vec![0u8; 256];
    let mut enc_structure_buf = vec![0u8; pt_len + 512];
    let mut ciphertext_buf = vec![0u8; pt_len + 32];
    let mut out = vec![0u8; pt_len + 1024];

    let n = Encrypt0Builder::new(&[], &[])
        .algorithm(alg)
        .payload(Payload::Attached(plaintext.as_slice()))
        .nonce(nonce.as_slice())
        .external_aad(&aad)
        .encrypt_with_cose_key(
            &key,
            &mut protected_buf,
            &mut enc_structure_buf,
            &mut ciphertext_buf,
            &mut out,
        )?;

    let message = &out[..n];
    if json {
        let cose_hex = deliver(args.output.as_deref(), message)?;
        emit(json!({
            "command": "encrypt0 encrypt",
            "ok": true,
            "algorithm": alg_name(alg),
            "key": path_json(Some(&args.key)),
            "input": path_json(args.input.as_deref()),
            "output": path_json(args.output.as_deref()),
            "plaintext_bytes": pt_len,
            // Reported because a nonce generated here is otherwise unrecoverable without
            // decoding the artifact, and because a caller reusing one with the same key destroys
            // the confidentiality of both messages -- so it is worth being able to see.
            "nonce_hex": hex::encode(&nonce),
            "bytes": message.len(),
            "cose_hex": cose_hex,
        }));
    } else {
        write_output(args.output.as_deref(), message)?;
    }
    Ok(Outcome::Done)
}

pub fn decrypt(args: DecryptArgs, json: bool) -> Result<Outcome, CliError> {
    let key_bytes = read_file(&args.key)?;
    let key = CoseKey::decode(&key_bytes).map_err(CliError::Cose)?;
    let input = read_input(args.input.as_deref())?;
    let aad = decode_hex_arg(args.aad.as_deref())?;

    let encrypt0 = decode_encrypt0(&input).map_err(CliError::Cose)?;
    let ciphertext_len = encrypt0.ciphertext.map(|c| c.len()).unwrap_or(0);

    let mut enc_structure_buf = vec![0u8; ciphertext_len + 512];
    let mut plaintext_buf = vec![0u8; ciphertext_len];

    // The algorithm the artifact declares, which is the one that was applied: there is no `--alg`
    // on decrypt. `None` would have failed the decrypt below, but it is reported rather than
    // assumed so that the response never names an algorithm the artifact did not.
    let algorithm = encrypt0.effective_algorithm().map(alg_name);

    let result = decrypt_encrypt0_with_cose_key(
        &encrypt0,
        &key,
        &aad,
        None,
        &mut enc_structure_buf,
        &mut plaintext_buf,
    );

    // A failed AEAD tag arrives as `CoseError::InvalidSignature`, and it is a verdict, not a
    // fault: the ciphertext was not produced by a holder of this key under this nonce and AAD.
    // The plaintext behind a failed tag is unauthenticated attacker input and is never released,
    // which is the one rule a COSE_Encrypt0 consumer cannot be allowed to get wrong.
    let plaintext = CliError::verdict(result)?.map(|n| &plaintext_buf[..n]);

    if json {
        let (plaintext_hex, plaintext_bytes, output) = match plaintext {
            Some(pt) => (
                deliver(args.output.as_deref(), pt)?,
                json!(pt.len()),
                path_json(args.output.as_deref()),
            ),
            None => (Value::Null, Value::Null, Value::Null),
        };
        emit(json!({
            "command": "encrypt0 decrypt",
            "ok": true,
            "valid": plaintext.is_some(),
            "algorithm": algorithm,
            "key": path_json(Some(&args.key)),
            "input": path_json(args.input.as_deref()),
            "output": output,
            "bytes": input.len(),
            "plaintext_bytes": plaintext_bytes,
            "plaintext_hex": plaintext_hex,
        }));
    } else if let Some(pt) = plaintext {
        match args.output {
            Some(ref path) => write_output(Some(path.as_path()), pt)?,
            None => println!("{}", hex::encode(pt)),
        }
    } else {
        eprintln!("error: decryption failed: the authentication tag did not check");
    }

    if plaintext.is_some() {
        Ok(Outcome::Done)
    } else {
        Ok(Outcome::NotAuthentic)
    }
}
