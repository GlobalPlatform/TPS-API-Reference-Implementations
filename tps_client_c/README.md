# tps_client_c

A reference implementation of the C language API for the GlobalPlatform
Trusted Platform Services TPS Client API.

The crate generates a C-linkable static library and includes a (very minimal) 
example of calling the TPS Client API from C.

## License

The `tps_client_c` crate is MIT licensed.

## Example

There is an extremely minimal example of calling `tps_client_c` from a C
program in the c_example directory. This example does depend on the C
standard library, even though the Rust components have no requirement for
a standard library.

## Operation

The crate exports the seven functions the specification requires
(`TPSC_CancelTransaction`, `TPSC_CloseSession`, `TPSC_DiscoverServices`,
`TPSC_ExecuteTransaction`, `TPSC_FinalizeTransaction`,
`TPSC_InitializeTransaction` and `TPSC_OpenSession`) as wrappers over
`tps_client_api`, with some basic sanitization of the inputs (checking for
NULL pointers and the like).

Five of those correspond one-to-one with a `tps_client_api` function. The
remaining two do not, because the Rust API has no `initialize_transaction` or
`finalize_transaction` to wrap: it uses `MessageBuf`, whose constructor and
`Drop` do that work, so the two C entry points are implemented against the
same underlying `MessageBuffer` rather than against a Rust function of the
same name.

## Checking the unsafe code

Most of this crate is necessarily `unsafe` — it exists to hand raw pointers across the C ABI — so
it is checked by more than the compiler:

- `./run_miri.sh -p tps_client_c` runs the test suite under Miri, which does detect the aliasing
  and pointer-provenance violations that `cargo test` cannot. Both Miri aliasing models (Stacked
  Borrows and, with `-t`, Tree Borrows) report no undefined behaviour. Three real soundness bugs
  were found and fixed this way, all of them in `from_raw_parts*` call sites that compiled
  cleanly and passed their tests.
- `cargo clippy -p tps_client_c --all-targets --features std` is clean.

## Limitations

- There is deliberately no `trace` feature here, although `tps_client_api` has one. `func_trace`'s
  attribute macro is built on `syn` 1.0, which cannot parse edition 2024's `#[unsafe(no_mangle)]`,
  and every function this crate exports carries that attribute. See the comment in `Cargo.toml`
  for what it would take to put tracing back on the C ABI surface.
- A test must reach the `unsafe` operation it covers for Miri to say anything about it; tests that
  only exercise early-return paths do not. Two tests are excluded from Miri runs because they
  spawn a subprocess, each marked `#[cfg_attr(miri, ignore = "...")]` at the test itself.