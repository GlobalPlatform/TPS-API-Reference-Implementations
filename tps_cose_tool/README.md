# tps_cose_tool

Provides `cose-tool`, a command line tool for COSE_Sign1 and COSE_Encrypt0 operations
([RFC 9052](https://www.rfc-editor.org/info/rfc9052)) together with basic COSE key inspection.
The cryptography and encoding are entirely `tps_cose`'s (built with its `ring` and `std`
features); this crate is a CLI over them.

It is useful both as a working example of the `tps_cose` API and as a way to produce and check
COSE artifacts from a shell or a test script — for instance to verify that an artifact signed
by an embedded target validates on a host.

## What is provided

- Binaries
  - `cose-tool`, with the subcommands described below. `--json` is accepted anywhere in the
    command line and reports the operation as one line of JSON instead of as prose and raw bytes.
  - `gen-testdata`, which regenerates the fixtures in `testdata/`. It takes no arguments and
    writes to a path derived from the crate's manifest directory.

This crate has no library target.

### `cose-tool sign1`

| Command | Effect |
|---|---|
| `sign --key <file> [--input <file>] [--output <file>] [--aad <hex>]` | Sign a payload, producing a COSE_Sign1 message |
| `verify --key <file> [--input <file>] [--output <file>] [--aad <hex>]` | Verify a COSE_Sign1 message and recover its payload |

Signing requires a private key; verification accepts either a private or a public key file.
Two algorithms are supported, selected by the key's own type rather than by a flag: EC2 P-256
(ES256) and OKP Ed25519 (EdDSA).

### `cose-tool encrypt0`

| Command | Effect |
|---|---|
| `encrypt --key <file> [--input <file>] [--output <file>] [--alg <alg>] [--nonce <hex>] [--aad <hex>]` | Encrypt plaintext, producing a COSE_Encrypt0 message |
| `decrypt --key <file> [--input <file>] [--output <file>] [--aad <hex>]` | Decrypt a COSE_Encrypt0 message |

The key file must be a COSE Symmetric key whose length matches the chosen algorithm.
`--nonce` is generated randomly (via `ring::rand::SystemRandom`) when omitted, which is what
you normally want — a nonce must never be reused with the same key. Accepted `--alg` values:

| `--alg` | Key | Nonce | Tag |
|---|---|---|---|
| `a128gcm` (default) | 128-bit | 12 bytes | 16 bytes |
| `a128ccm-16-64-128` | 128-bit | 13 bytes | 8 bytes |
| `a128ccm-16-64-256` | 256-bit | 13 bytes | 8 bytes |
| `a128ccm-64-64-128` | 128-bit | 7 bytes | 8 bytes |
| `a128ccm-64-64-256` | 256-bit | 7 bytes | 8 bytes |
| `a128ccm-16-128-128` | 128-bit | 13 bytes | 16 bytes |
| `a128ccm-16-128-256` | 256-bit | 13 bytes | 16 bytes |
| `a128ccm-64-128-128` | 128-bit | 7 bytes | 16 bytes |
| `a128ccm-64-128-256` | 256-bit | 7 bytes | 16 bytes |

The `a128ccm-` prefix is carried by every CCM variant, including the ones taking a 256-bit key;
read the key size off the last component (`AES-CCM-{L}-{tag}-{key}`, as named in RFC 9053 §4.2),
not off the prefix.

### `cose-tool key info <file>`

Prints a stored COSE key's type, and its curve and whether a private component is present
(asymmetric keys) or its length in bytes (symmetric keys), along with its key ID if it has one.
It does not print key material.

### Input and output conventions

`--input` defaults to stdin and `--output` to stdout throughout. Where a command's output is a
COSE message or a plaintext file, stdout receives raw binary; where the output is a recovered
payload and `--output` was omitted, it is hex-encoded instead so that it is safe to print to a
terminal. `--aad` is hex and defaults to empty, and must match between the two halves of a
sign/verify or encrypt/decrypt pair — if it does not, verification or decryption fails, which
is the point of it.

Failures are reported on stderr as `error: <message>` with exit status 1.

## Machine-readable output

Four of the five commands write a *document* to stdout — a COSE message, a recovered payload, a
plaintext — so there is nowhere in the default output to report a size, a path or a failure
without corrupting it. `--json` moves the document inside a one-line envelope on stdout and
leaves stderr empty, so one line is read from one stream whatever happened.

```bash
cose-tool --json sign1 sign --key testdata/eddsa_private.cbor --input testdata/payload.txt
# {"algorithm":"EdDSA","bytes":93,"command":"sign1 sign","cose_hex":"8443a10127a054546869…",
#  "input":"testdata/payload.txt","key":"testdata/eddsa_private.cbor","ok":true,
#  "output":null,"payload_bytes":20}
```

Two fields answer two different questions, following `cddl check-cbor --json`:

- `ok` — whether the command reached a verdict at all. `false` carries an `error` object with a
  `message` for a human and a `kind` to branch on — `io`, `cose`, `hex`, `unsupported` or
  `internal` — and no verdict.
- `valid` — the verdict itself, on `sign1 verify` and `encrypt0 decrypt`.

A COSE_Sign1 that does not verify is not a failure of the tool: the command did its job and the
answer is no. So it reports `ok: true, valid: false`, and `ok: false` is reserved for the cases
where there is no answer. Exit codes are unchanged: 0 for a successful operation or a positive
verdict, 1 for anything else, so a shell script that only checks the status keeps working.

**A negative verdict releases nothing.** `payload_hex`/`plaintext_hex`, the byte count and
`output` are all `null`, and no file is written even when `--output` named one:

```bash
cose-tool --json sign1 verify --key testdata/eddsa_public.cbor --input tampered.cbor
# {"algorithm":"EdDSA","command":"sign1 verify","input":"tampered.cbor",
#  "key":"testdata/eddsa_public.cbor","key_id":null,"ok":true,"output":null,
#  "payload_bytes":null,"payload_hex":null,"valid":false}
```

The payload behind a failed signature, or the plaintext behind a failed AEAD tag, is
attacker-controlled input, and a caller that reads `ok` without reading `valid` would otherwise
act on it. `key_id` is reported even though it is `null` for every artifact this tool produces —
nothing here writes a `kid` header — because its absence is what a verifier needs to know.

Where there is nowhere else for a document to go it is inlined as hex, and `--output` is
therefore also how a caller keeps a payload out of its own transcript: pass `--output` and the
envelope carries the sizes alone with the hex field `null`. A file written with `--output` is
byte-identical with and without `--json`.

(This paragraph said "pass `-o`" until the documentation audit. `cose-tool` defines no short
flags at all — `-o` is rejected with exit status 2 — so the instruction did not work. `edn-tool`
accepts `-o`, which is the likely origin of the habit.)

`encrypt0 encrypt` additionally reports `nonce_hex`, because a nonce generated here is otherwise
unrecoverable without decoding the artifact, and because reusing one with the same key destroys
the confidentiality of both messages. `algorithm` is reported in the spelling `--alg` accepts,
so it can be fed straight back in; on `encrypt0 decrypt` it is read off the artifact.

`key info --json` names every field for every key type, with `null` where one does not apply,
rather than printing the variable set of lines the prose output does:

```bash
cose-tool --json key info testdata/aes128gcm_key.cbor
# {"algorithm":null,"command":"key info","curve":null,"curve_label":null,
#  "has_private_key":true,"key":"testdata/aes128gcm_key.cbor","key_bytes":16,"key_id":null,
#  "key_type":"Symmetric","key_type_label":4,"ok":true}
```

`has_private_key` is `true` for a symmetric key, where the prose output says nothing at all: `k`
is the whole key and there is no public half, so the file is not safe to hand on.

## Test data

`testdata/` holds IETF test vector keys and a sample payload; see `testdata/README.md` for
their provenance. They are published test vectors with published private keys, so they are
suitable for examples and tests and for nothing else.

```bash
# Sign with ES256, then verify with the matching public key
cose-tool sign1 sign --key testdata/es256_private.cbor \
    --input testdata/payload.txt --output signed.cbor
cose-tool sign1 verify --key testdata/es256_public.cbor --input signed.cbor
# Signature verified.
# 546869732069732074686520636f6e74656e742e

# Verify and recover the payload as a file rather than as hex
cose-tool sign1 verify --key testdata/es256_public.cbor \
    --input signed.cbor --output payload_out.txt

# Encrypt and decrypt, with external AAD
cose-tool encrypt0 encrypt --key testdata/aes128gcm_key.cbor --aad 00112233 \
    --input testdata/payload.txt --output enc.cbor
cose-tool encrypt0 decrypt --key testdata/aes128gcm_key.cbor --aad 00112233 \
    --input enc.cbor --output plain.txt

# Inspect a key
cose-tool key info testdata/es256_private.cbor
```

## License

`tps_cose_tool` is MIT licensed.
