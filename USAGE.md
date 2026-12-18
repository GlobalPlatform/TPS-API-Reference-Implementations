# Usage Guide Walkthrough

This guide shows how to use the CBOR (`tps_minicbor`) and COSE (`tps_cose`) APIs. Examples are
small, `no_std`-friendly, and focus on safe construction.

Every snippet below is compiled and run as written, against `tps_minicbor` with
`float, deterministic_encoding, standard_tags, std` and `tps_cose` with `std, ring`.

## tps_minicbor

### Encode a single value

```rust
use tps_minicbor::encode;

let mut buf = [0u8; 16];
let len = encode(&42u64, &mut buf).unwrap();
assert_eq!(&buf[..len], &[0x18, 0x2a]);
```

### Encode with the builder API

Use `array()`, `array_with_len()`, `map()`, and `map_with_len()` to create containers. These
builders enforce correct item counts and map key/value pairing. The `_with_len` forms write a
definite-length head immediately; the bare forms back-patch the length at `end()`, which costs a
little scratch work but means you need not know the count up front. (Inside an `ArrayBuilder` or
`MapBuilder` the nested constructors are spelled `array_len()` and `map_len()`; the longer names
are the `Encoder`'s.)

```rust
use tps_minicbor::Encoder;

let mut buf = [0u8; 32];
let mut enc = Encoder::<4>::new(&mut buf);

let mut array = enc.array_with_len(3).unwrap();
array.insert(1u8).unwrap();
array.insert("two").unwrap();
array.insert(&[3u8, 4, 5][..]).unwrap();
array.end().unwrap();

assert_eq!(enc.encoded(), &[0x83, 0x01, 0x63, 0x74, 0x77, 0x6f, 0x43, 0x03, 0x04, 0x05]);
```

### Encode a map with typed values

```rust
use tps_minicbor::Encoder;

let mut buf = [0u8; 32];
let mut enc = Encoder::<4>::new(&mut buf);

let mut map = enc.map_with_len(2).unwrap();
map.insert_key_value("a", 1u8).unwrap();
map.insert_key_value("b", true).unwrap();
map.end().unwrap();

assert_eq!(enc.encoded(), &[0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0xf5]);
```

### Encode tags

Use `tag(tag_number)` to create a tag builder, then `item(...)` for the tagged value.

```rust
use tps_minicbor::Encoder;

let mut buf = [0u8; 16];
let mut enc = Encoder::<4>::new(&mut buf);
enc.tag(24).unwrap().item("dIETF").unwrap();

assert_eq!(enc.encoded(), &[0xd8, 0x18, 0x65, 0x64, 0x49, 0x45, 0x54, 0x46]);
```

### Deterministic encoding

When deterministic encoding is enabled, map keys are ordered canonically at `end()`. The scratch
buffer must be at least as long as the output buffer, so `new_deterministic` returns a `Result`
where `new` does not.

```rust
use tps_minicbor::Encoder;

let mut buf = [0u8; 32];
let mut scratch = [0u8; 32];
let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();

let mut map = enc.map().unwrap();
map.insert_key_value("b", 2u8).unwrap();
map.insert_key_value("a", 1u8).unwrap();
map.end().unwrap();

assert_eq!(enc.encoded(), &[0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02]);
```

### Decode values

`Decoder::decode` returns the next data item as an `Item`, which is what you want when the shape
of the input is not known in advance:

```rust
use tps_minicbor::{Decoder, Item};

let data = [0x18, 0x2a];
let mut dec = Decoder::new(&data);
let item = dec.decode().unwrap();
assert!(matches!(item, Item::Unsigned(42)));
```

When you do know the type, `Decoder::decode_item` goes through the `Decode` trait and gives it to
you directly. The free function `tps_minicbor::decode` is the same thing for a one-item buffer:

```rust
use tps_minicbor::{Decoder, decode};

let data = [0x18, 0x2a];

let mut dec = Decoder::new(&data);
let value: u64 = dec.decode_item().unwrap();
assert_eq!(value, 42);

let value: u64 = decode(&data).unwrap();
assert_eq!(value, 42);
```

### Validated simple values

Use `Simple::new` to ensure only valid CBOR simple values are constructed.

```rust
use tps_minicbor::{Encoder, Simple};

let mut buf = [0u8; 8];
let mut enc = Encoder::<4>::new(&mut buf);
let simple = Simple::new(16).unwrap();
enc.insert(simple).unwrap();
assert_eq!(enc.encoded(), &[0xf0]);
```

## tps_cose

`Sign1Builder` is a typestate: its two type parameters record whether an algorithm and a payload
have been supplied. `encode_protected` exists only once `.algorithm(...)` has been called, and
`encode` only once both `.algorithm(...)` and `.payload(...)` have. A COSE_Sign1 that is missing
either is therefore not a value you can hold — it is a program that does not compile.

The algorithm is set with `.algorithm(Algorithm::Es256)`, not by putting it in the protected
header slice: `HeaderParam` has no `Algorithm` variant, because algorithm placement in the
protected bucket is the builder's job, not the caller's. The slices passed to `new` are the
*other* protected and unprotected parameters (`KeyId`, `ContentType`, `Critical` and so on).

### Build and encode COSE_Sign1

```rust
use tps_cose::{Algorithm, Payload, Sign1Builder};

let builder = Sign1Builder::new(&[], &[])
    .algorithm(Algorithm::Es256)
    .payload(Payload::Attached(b"msg"));

let mut protected_buf = [0u8; 32];
let mut out = [0u8; 128];
let signature = [0u8; 64]; // a real signature comes from a Signer

let len = builder.encode(&mut out, &mut protected_buf, &signature).unwrap();
assert!(len > 0);
```

`Payload` is an enum rather than an `Option`, and both variants carry bytes.
`Payload::Attached(bytes)` puts them in the message's payload slot. `Payload::Detached(bytes)`
encodes CBOR `null` in that slot but still signs over `bytes`, for a payload the recipient
obtains some other way. The distinction is normative in RFC 9052 §4.1, and because a detached
payload is still signed, `None` cannot stand for it.

### Encode Sig_structure for signing

The `Sig_structure` is the byte string that is actually signed. Build it from the encoded
protected header, which is why this step needs the algorithm but not yet the payload:

```rust
use tps_cose::{Algorithm, Sign1Builder, encode_sig_structure};

let builder = Sign1Builder::new(&[], &[]).algorithm(Algorithm::Es256);
let mut protected_buf = [0u8; 32];
let protected_len = builder.encode_protected(&mut protected_buf).unwrap();
let protected_bytes = &protected_buf[..protected_len];

let mut out = [0u8; 128];
let len = encode_sig_structure(protected_bytes, b"", b"payload", &mut out).unwrap();
assert!(len > 0);
```

### Decode COSE_Sign1

```rust
use tps_cose::{Algorithm, Payload, Sign1Builder, decode_sign1};

let builder = Sign1Builder::new(&[], &[])
    .algorithm(Algorithm::Es256)
    .payload(Payload::Attached(b"msg"));
let mut protected_buf = [0u8; 32];
let signature = [0u8; 64];
let mut out = [0u8; 128];
let len = builder.encode(&mut out, &mut protected_buf, &signature).unwrap();

let sign1 = decode_sign1(&out[..len]).unwrap();
assert_eq!(sign1.payload, Some(b"msg".as_slice()));
```

## Feature flags

`tps_minicbor` (no default features):

- `float`: floating-point encoding/decoding, with smallest-width encoding and canonical NaN.
  Without it, float values can be neither encoded nor decoded.
- `deterministic_encoding`: canonical map ordering using a caller-provided scratch buffer, and
  duplicate-key detection.
- `standard_tags`: RFC 8949 standard tags.
- `std`: `std::error::Error` impls and I/O sink support for diagnostic output. Not required for
  string or byte-string map keys, which work on `no_std` too.
- `diagnostic`: CBOR diagnostic notation output. Implies `std`.
- `edn`: the CBOR extended diagnostic notation (EDN) parser and writer. Implies `std` and `float`.
- `spans`: byte ranges alongside decoded items (`Decoder::decode_with_span`), for mapping a
  diagnostic back to its position in the input.

No configuration supports indefinite-length encoding; that is a deliberate design decision for
constrained targets.

`tps_cose` (no default features):

- `alloc`: optional allocation.
- `std`: standard library support. Implies `alloc`.
- `ring`: the `ring`-backed crypto provider — ES256 and EdDSA signing and verification, and
  AES-CCM for COSE_Encrypt0, by way of the `aes` and `ccm` crates. Implies `std`.
- `float`: forwards to `tps_minicbor/float`, so header parameters can carry floats.
- `cose_sign`: the multi-signer `COSE_Sign` message (`SignBuilder`, `decode_sign`, `verify_sign`)
  in addition to the single-signer `COSE_Sign1`.

Building `tps_cose` with `ring` needs `CFLAGS=-fno-lto CXXFLAGS=-fno-lto` in the environment; see
the build-dependencies section of the root `README.md`.
