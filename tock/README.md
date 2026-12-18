# TockOS bare-metal build (Phase 6)

Builds and runs the TPS Client API reference implementation (client + ROT13
service, as two separate Tock processes over Tock IPC) on two targets:

- Raspberry Pi Pico (Arm Cortex-M0+, `thumbv6m-none-eabi`) — your hardware, manual flash/observe.
- Pavona/Ibex (`earlgrey-cw310`, RISC-V, `riscv32imc-unknown-none-elf`) — run under Pavona's
  vendored QEMU, automated serial-output check.

See `specifications/TPS_CLIENT_API_PLAN.md` (Phase 6) for the full design and status.

## Layout

- `third_party/tock` — Tock kernel, submodule pinned at Pavona's vendored commit.
- `third_party/libtock-rs` — Tock Rust userspace runtime, submodule pinned at Pavona's vendored commit.
- `third_party/elf2tab` — TBF packaging tool, submodule pinned at Pavona's vendored commit.
- `patches/earlgrey-cw310-enable-ipc.patch` — enables the IPC capsule on the `earlgrey-cw310` board
  (upstream ships it disabled); apply to `third_party/tock` before building for Ibex. **See
  "Patch state" below: this does not apply cleanly at the current submodule pin.**
- `patches/hifive1-enable-ipc.patch` — the same change for the `hifive1` board, from the earlier
  generic-RISC-V bring-up that preceded the Ibex work. `run_qemu_test.sh` goes with it: a plain
  `qemu-system-riscv32 -machine virt` runner, superseded for validation purposes by
  `run_opentitan_test.sh` and kept only because it needs no vendored QEMU.
- `tock_ipc`, `tock_connector`, `tock_rot13_client`, `tock_rot13_service` — this project's crates.

This directory is its own Cargo workspace, deliberately isolated from the repo root workspace, so
that the root `cargo build --workspace` (host targets only) is unaffected.

## Required local setup

1. Rust targets: `rustup target add thumbv6m-none-eabi riscv32imc-unknown-none-elf`
2. A toolchain able to satisfy both `third_party/tock`'s `rust-toolchain.toml` (at the current pin,
   `nightly-2026-04-21` with `rust-src`, `llvm-tools` and `miri`) and `third_party/libtock-rs`'s
   (stable `1.88`, its MSRV) — these apply automatically via rustup overrides when building inside
   each submodule, so read the two files rather than trusting this line after a submodule bump.
3. `elf2tab`: build from the submodule (`cargo install --path third_party/elf2tab`), or `cargo
   install elf2tab` if a compatible published version is acceptable.
4. `elf2uf2-rs` (built from crates.io) for flashing the Pico:
   `cargo install elf2uf2-rs --no-default-features` (the default features pull in `libudev`, for
   auto-detecting the BOOTSEL drive — not needed by `flash_pico.sh`, which copies the UF2 manually).
   Also needs GNU `objcopy` (not LLVM's `llvm-objcopy`) — see the Pico section below for why.
5. The lowRISC QEMU binary already vendored by your Pavona checkout
   (`qemu-ot-earlgrey-v9.2.0-2025-02-11-x86_64-unknown-linux-gnu`) — point the Ibex test script at
   it; it is not vendored in this repo.

## Submodules

Initialize/update with:

```
git submodule update --init tock/third_party/tock tock/third_party/libtock-rs tock/third_party/elf2tab
```

The pins recorded in this repository are:

- `tock/third_party/tock` @ `7a79a1d119f85e6fb5945cee27e341334f42e4e8`
- `tock/third_party/libtock-rs` @ `39c8cd8894c4164c3c785388e461c41be4cc8d44`
- `tock/third_party/elf2tab` @ `987394f297b50a271105f033f539e46f10faa3b6`

All three were bumped in `e2f2b7a7` (the 0.10 / edition-2024 pass). The Phase 6 Ibex/QEMU
round-trip test was validated against the earlier pins — `e81987f6`, `a2c6ad80` and `2f0e2f0e`,
which were what Pavona vendored at the time — and has not been re-run since the bump.

### Patch state

Neither patch in `patches/` applies at the current `third_party/tock` pin, checked with
`git apply --check`:

- `earlgrey-cw310-enable-ipc.patch` targets `boards/opentitan/src/main.rs`, which upstream has
  since split into per-board directories; the file is now
  `boards/opentitan/earlgrey-cw310/src/main.rs`, and the hunks do not apply there either.
- `hifive1-enable-ipc.patch` fails on the first hunk.

The submodule is checked out clean at the pin, so IPC is currently compiled out
(`kernel_loop(..., None::<&kernel::ipc::IPC<0>>, ...)` in the `earlgrey-cw310` `main.rs`) and must
be enabled by hand, or the patch refreshed, before the Ibex build will work.

One further kernel change is needed and has never been captured as a patch file at all (plan
ruling R17): `find_app` in `boards/opentitan/earlgrey-cw310/src/otbn.rs` calls
`get_package_name().unwrap()` on every TBF header it scans, and panics on the padding entry that
`build_opentitan.sh` inserts between the two apps. It must be made to skip a header with no
package name. The current checkout still has the unpatched `unwrap()`.

## Pavona/Ibex (QEMU, automated)

```
./build_opentitan.sh      # builds both apps, packages apps.bin
./run_opentitan_test.sh   # boots the kernel under QEMU, asserts the round-trip PASS marker
```

The `earlgrey-cw310` kernel itself is built separately, via `make` inside WSL2 (board-level `cargo
build` fails with linker errors — the board Makefile supplies required `RUSTFLAGS`/linker-script
wiring that plain `cargo build` does not):

```
wsl -d Ubuntu-24.04
cd third_party/tock/boards/opentitan/earlgrey-cw310
make
```

Enable the IPC capsule in the `third_party/tock` submodule first — upstream ships this board with
it compiled out. `patches/earlgrey-cw310-enable-ipc.patch` is the change that was made, but it no
longer applies at the current pin; see "Patch state" above, along with the `find_app` fix that has
no patch file.

## Raspberry Pi Pico (manual, real hardware)

This target needs your physical Pico attached, so it isn't automated — build it, flash it, then
watch the serial console yourself.

1. Build the kernel (inside WSL2, same reason as Ibex above):

   ```
   wsl -d Ubuntu-24.04
   cd third_party/tock/boards/raspberry_pi_pico
   make
   ```

2. Build both apps and package them:

   ```
   ./build_pico.sh
   ```

3. Produce a flashable UF2 (merges `build/pico/apps.bin` into the kernel's `.apps` section, then
   converts to UF2):

   ```
   ./flash_pico.sh
   ```

   Run this under WSL2 — it needs GNU `objcopy` and `elf2uf2-rs` on `PATH`. LLVM's `llvm-objcopy`
   (the one bundled with the Rust toolchain) can't do this: it refuses to grow the kernel's `.apps`
   placeholder section in place, since that section sits inside an already-loaded ELF segment. GNU
   binutils' `objcopy` (already on WSL2's `PATH` via `build-essential`) handles it correctly.

4. Flash: hold the **BOOTSEL** button on the Pico, plug it in over USB while still holding it, then
   release. It mounts as a USB mass-storage drive (`RPI-RP2`). Copy
   `build/pico/raspberry_pi_pico-with-apps.uf2` onto that drive. The Pico reboots automatically into
   the new kernel+apps.

5. Observe: open a serial console on the port the Pico enumerates as (`/dev/ttyACM0` on Linux; under
   WSL2, USB serial devices are not passed through automatically, so you'll most likely need to open
   the console from Windows itself — e.g. via PuTTY or `python -m serial.tools.miniterm` against the
   Pico's `COMn` port — at 115200 baud). Expect the same round-trip sequence as the Ibex/QEMU test:
   `debug: service_discovery found 1`, `debug: open_session ok`, `debug: ciphertext = ...`, and
   finally `tock_rot13_client: PASS` (or `FAIL`, with a preceding `debug:` line indicating which step
   failed).

Both apps' RAM addresses (`0x20004000` for the client, `0x20014000` for the service, each 32K) were
checked against the real linked kernel's `_sappmem`/`_eappmem` bounds (obtained via `nm` on the built
kernel: `0x200034ac`–`0x20042000`) to confirm neither app's RAM region overlaps the kernel's own
memory or the other app's region. This does not match `libtock-rs`'s own hardcoded `PLATFORMS` table
entry for `raspberry_pi_pico` (which claims a RAM start of `0x20012000`) — that table is only
consulted when building via `LIBTOCK_PLATFORM` instead of explicit `LIBTOCK_LINKER_*` addresses
(which is what `build_pico.sh` uses), so the mismatch doesn't affect this build.
