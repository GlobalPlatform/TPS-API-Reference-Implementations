# tps_client_api

This crate contains a reference implementation for the GlobalPlatform
Trusted Platform Services API.

The crate implements the whole of the Rust-side API surface described below, and is complete
through Phase 6 of `specifications/TPS_CLIENT_API_PLAN.md` — which is the living plan, decision
record and errata list for this work, and the place to look for what remains.

It builds and runs both on desktop-class machines (with the `std` feature, for understanding the
APIs and for developing and specifying services) and bare-metal on constrained devices. The
bare-metal path is not a projection: `tock/` runs this crate unmodified as a TockOS process
against the ROT13 service in a second process over Tock IPC, with an automated round-trip test on
the OpenTitan/Ibex `earlgrey-cw310` board under QEMU, and build/package/flash tooling for the
Raspberry Pi Pico.

`no_std` is the default configuration and is checked by
`cargo check -p tps_client_common -p tps_error -p tps_connector -p tps_client_api`. A `no_std`
consumer must register a `critical_section::Impl` of its own — the global service store needs one
at link time, and the `std` feature is what supplies it on a host. See the comments in
`Cargo.toml` and `tock/tock_rot13_client` for a worked example.

## License

`tps_client_api` is MIT licensed.

## Basics of operation

The TPS Client API provides a common mechanism for communicating with standard
services which would normally execute on a Secure Component such as a TEE,
Secure Element or TPM. Communication with these services takes the form of
[CBOR (RFC 8949)](https://www.rfc-editor.org/rfc/rfc8949.html) messages.

The TPS Client API exports two normative interfaces. The one defined in
the top module of this crate (the normative Rust API) and a C language API
generated from definitions in the `tps_client_c` crate.

At the top level there are a set of exported functions:

- `cancel_transaction`: request cancellation of a pending operation. This
  reference implementation is single-threaded and synchronous throughout, so
  it is a no-op in practice — there is never an in-progress call on another
  thread left to cancel — but it is implemented so that a Connector
  supporting genuine concurrent cancellation can be plugged in without
  further changes to this layer.
- `close_session`: close a session
- `execute_transaction`: perform an operation on a session which is connected to
  a service.
- `open_session`: Open a session to a specific service running on a specified
  Secure Component.
- `service_discovery`: Determine which services are available on a given device,
  and what Secure Components they are running on.

## `MessageBuf`

`MessageBuf` (`message_buf.rs`) is an RAII wrapper around the shared
`MessageBuffer` type used by `execute_transaction` and `cancel_transaction`
to hold transaction request/response data. Constructing a `MessageBuf` over
a caller-owned `&mut [u8]` performs the equivalent of the spec's
`TPSC_InitializeTransaction`; dropping it performs the equivalent of
`TPSC_FinalizeTransaction` (sanitizing the backing buffer and resetting the
message size), per Annex A.3.2's informative `SafeMessageBuf` sketch. This
removes the need for Rust callers to invoke initialize/finalize explicitly.

## Features

- `std` — host-side testing and tooling. Forwards to the `std` feature of every dependency that
  has one, including `critical-section/std`, which registers the `critical_section::Impl` that the
  global service store needs at link time.
- `trace` — function entry/exit tracing of the Rust API via `func_trace`, at 16 call sites.
  Implies `std`. Note that `tps_client_c` deliberately has no such feature: `func_trace`'s macro
  is built on `syn` 1.0, which cannot parse edition 2024's `#[unsafe(no_mangle)]`, and every
  function that crate exports carries one. The Rust layer is in any case where the traced argument
  values mean something; at the C ABI they are raw pointers.

## Current limitations

- One connector at a time, when statically linked. `CONNECTORS` has three slots, but static
  linking admits only one definition of the `TPSC_GetConnectorAPI` symbol, so only the first is
  filled. A build with several connectors needs either distinct exported names per connector or
  dynamic linking with `dlopen`/`dlsym`; see the `services.rs` doc comment on `connectors()`.
- Single-threaded and synchronous throughout, and not optimized for multi-threaded environments.
  This is what makes `cancel_transaction` a no-op in practice.
- Error-path coverage is reviewed rather than exhaustive; `CODE_REVIEW_CAMPAIGN.md` records what
  has been checked against the specification and what has not.
