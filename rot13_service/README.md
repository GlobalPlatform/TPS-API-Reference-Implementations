# ROT13 Service

An implementation of a minimal TPS Service in Rust, in this case
implementing ROT13 ciphering.

> It goes without saying that ROT13 offers absolutely no security
> whatsoever. ROT13 is used here to eliminate any focus on the
> cryptographic aspects of a service.

Messages are defined in [CBOR (RFC8949)](https://www.rfc-editor.org/rfc/rfc8949.html).
We use [CDDL (RFC8610)](https://www.rfc-editor.org/rfc/rfc8610) to define the
allowed message contents. At least some familiarity with CBOR and CDDL is
helpful to understand the following.

## License

`rot13_service` is MIT licensed.

## Supported messages

- `TPS_GetFeatures_Req`: #6.1
- `TPS_GetFeatures_Rsp`: #6.1
- `GPP_ROT13_Encrypt_Req`: #6.10
- `GPP_ROT13_Encrypt_Rsp`: #6.10
- `GPP_ROT13_Decrypt_Req`: #6.11
- `GPP_ROT13_Decrypt_Rsp`: #6.11

The underlying transformation is identical in both directions, as ROT13 is its own inverse, so
which of the two is called does not change the bytes produced. The response does differ: the
reply to an encrypt request is tagged `#6.10` and the reply to a decrypt request `#6.11`, even
though the map key carrying the result is 1 in both cases (`GPP_ROT13_CIPHERTEXT_KEY` and
`GPP_ROT13_PLAINTEXT_KEY` are both 1 — the names record intent, not distinct wire encodings).

### Service Discovery

 Like all TPS Services, it is required to respond to the standard connector message
 `TPS_GetFeatures_Req`, returning `TPS_GetFeatures_Rsp`.

 For this service, `TPS_GetFeatures_Rsp` returns the following:

- `svc_name`: h'87bae713b08f5e28b9ee4aa6e202440e'
- `login_method`: [0]
- `$$svc_features` //= (128 => [0, 1])   // "encrypt" and "decrypt"

### Encrypt

 `GPP_ROT13_Encrypt_Req` is encoded in CDDL as follows:

 ```cddl
 GPP_ROT13_Encrypt_Req = #6.10 ({
   1 => tstr
})
```

The service responds with `GPP_ROT13_Encrypt_Rsp`, which is encoded as follows:

```cddl
GPP_ROT13_Encrypt_Rsp = #6.10 ({
  (1 => tstr / 2 => uint)
})
```

If map item 1 is present, "encryption" was successful and the `tstr` contains the "encrypted"
payload. If map item 2 is present, "encryption" failed and the `uint` value provides a helpful
error code as follows:

- 1: space character detected
- 2: numeric character detected
- 3: some other symbol detected — which also covers an empty input string
- 4: message was too large to process

> As this crate is intended to be able to be used in environments that
> do not support allocators, we use fixed length buffers. The input must be
> shorter than `MAX_STRING_SIZE`, which is 1024 bytes, so the longest string
> accepted is 1023 bytes. Only ASCII letters are transformed; anything else
> is one of the errors above, so in practice that is 1023 characters.

### Decrypt

`GPP_ROT13_Decrypt_Req` is encoded in CDDL as follows:

```cddl
GPP_ROT13_Decrypt_Req = #6.11 ({
  1 => tstr
})
```

The service responds with `GPP_ROT13_Encrypt_Rsp`, which is encoded as follows:

```cddl
 GPP_ROT13_Decrypt_Rsp = #6.11 ({
   (1 => tstr / 2 => uint)
})
```

If map item 1 is present, "decryption" was successful and the `tstr` contains the "decrypted"
payload. If map item 2 is present, "decryption" failed and the `uint` value provides a helpful
error code as follows:

- 1: space character detected
- 2: numeric character detected
- 3: some other symbol detected — which also covers an empty input string
- 4: message was too large to process

## Tests

Eight test cases cover the operation of the service: `cargo test -p rot13_service --features std`.
