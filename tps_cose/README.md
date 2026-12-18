# tps_cose

## Overview

A library implementing COSE (IETF RFCs 9052, 9053, 9054) on top of the
[`tps_minicbor`](../tps_minicbor) crate.

It currently supports `COSE_Sign1`, `COSE_Sign` and `COSE_Encrypt0` operations. `COSE_Key` can represent EC2 keys, OKP keys and symmetric keys for any curve identifier in `Curve`, but the `ring`-backed signing/verification implementation only covers:

- Asymmetric Elliptic Curve-based cryptography
  - ES256 (NIST P-256)
  - EdDSA (Ed25519)
- Symmetric cryptography
  - AES-GCM with 128 bit key
  - AES-CCM variants (16-64-128, 16-64-256, 64-64-128, 64-64-256, 16-128-128, 16-128-256, 64-128-128, 64-128-256).

`Curve` also has identifiers for P384, P521, X25519 and X448, but no signer/verifier implements them yet. In the current implementation the `ring` crate provides cryptographic operations, so it is fairly straightforward to add support for anything ring and the COSE standards support.

## Features

There is no `default` feature set.

- `ring`: the bundled cryptography — `sign_es256`, `sign_eddsa`, their verifiers, and the AEAD
  encrypt/decrypt paths. Implies `std`, and pulls in `aes` and `ccm` alongside `ring` for the
  AES-CCM modes. Without it the crate still builds `no_std` and still signs, through
  `Sign1Builder::sign`, which is generic over the `Signer` trait: a target that cannot take `ring`
  supplies its own backend rather than losing the operation.
- `cose_sign`: `COSE_Sign`, the multi-signer message. `COSE_Sign1` and `COSE_Encrypt0` do not need
  it.
- `std`, `alloc`: `std` implies `alloc`. The crate is otherwise `no_std`.
- `float`: forwards to `tps_minicbor/float`, for header parameters and claims carrying floats.

## IETF test vectors

`tests/Examples/` is a **verbatim vendored copy of the
[cose-wg/Examples](https://github.com/cose-wg/Examples) repository**, carrying its own Unlicense
`LICENSE`, and
`tests/Examples/README.md` and `tests/Examples/x509-examples/README.md` are that project's text,
not this one's. They describe the upstream tree — including directories this crate never reads —
and are deliberately left unedited so the copy stays diffable against upstream. Read them as
upstream documentation; where they and this section disagree, this section is the one about
`tps_cose`.

The crate exercises four slices of that tree, all of them gated on `ring`:

| Test target | Vectors | Reads |
|---|---|---|
| `ietf_examples.rs` | 9 `COSE_Sign1` (6 expected-fail), 10 `COSE_Encrypt0` (6 expected-fail) | `sign1-tests/`, `encrypted-tests/` |
| `sign1_vectors.rs` | the ES256 `sign1-tests` again, plus a tag-mismatch case | `sign1-tests/` |
| `sign1_eddsa.rs` | `eddsa-sig-01.json`, round trip and detached empty payload | `eddsa-examples/` |
| `sign.rs` (`cose_sign`) | 4 pass and 6 fail `COSE_Sign` cases | `sign-tests/`, `eddsa-examples/` |

`ietf_examples.rs` filters by algorithm rather than by filename: a case is loaded only if its
`alg` is `ES256` or `A128GCM`, so the counts above are what the harness selects out of the
directories, not the directories' sizes. An upstream vector for an algorithm this crate does not
implement is skipped silently, which is why adding one does not break the build.

An expected-fail vector is a vector the crate is required to *reject*; `matches_expectation()`
compares the observed outcome against the file's `fail` flag, so a forgery that verified would
fail the test just as a valid signature that did not.

## COSE_Sign1 with EdDSA

Requires the `ring` feature. The buffer sizes below are the example's, not a rule: the protected
headers, the `Sig_structure` and the message are each serialized into a caller-supplied buffer, so
all four have to be large enough for the payload in hand.

```rust
use tps_cose::*;

let payload = [1u8, 2, 3]; // Replace with real CBOR-encoded payload
let kid = [1u8]; // Put a real key ID
let protected = [HeaderParam::ContentType(ContentType::Uint(0))];
let unprotected = [HeaderParam::KeyId(kid.as_slice())];

// Buffers used during serialization
let mut protected_buf = [0u8; 64];      // Protected headers serialization buffer
let mut sig_structure_buf = [0u8; 128]; // Signature structure buffer
let mut signature_buf = [0u8; 128];     // Output signature buffer
let mut message = [0u8; 256];           // Signed message output

// Both are byte slices, 32 bytes each: `d` is the Ed25519 seed and `x` the public key.
// Substitute a real keypair; all-zeroes is a placeholder for the shape, not a usable key.
let d = [0u8; EdDsaPrivateKey::LEN];
let x = [0u8; EdDsaPublicKey::LEN];
let private = EdDsaPrivateKey { d: &d, x: &x };

let builder = Sign1Builder::new(&protected, &unprotected)
    .algorithm(Algorithm::EdDsa)
    .payload(Payload::Attached(&payload));
let msg_len = builder
    .sign_eddsa(
        &private,
        &mut protected_buf,
        &mut sig_structure_buf,
        &mut signature_buf,
        &mut message,
    )
    .expect("sign1 failure");
```


