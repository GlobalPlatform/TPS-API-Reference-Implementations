#!/usr/bin/env bash
#***************************************************************************************************
# Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
# SPDX-License-Identifier: MIT
#**************************************************************************************************/
#
# Assembles `CBOR IDE.app` around an already-built `cbor-ide`.
#
# Build first, then bundle -- this script compiles nothing, so that it can wrap a binary from any
# profile or from a CI artifact:
#
#     CFLAGS=-fno-lto CXXFLAGS=-fno-lto cargo build --release
#     macos/bundle.sh
#     open "target/release/CBOR IDE.app"
#
# The bundle is what makes a Finder double-click behave: Finder runs a bare Unix executable
# *through Terminal*, leaving a Terminal window open behind the application and still open after it
# quits. A `.app` is launched by LaunchServices instead, with no terminal anywhere in the picture.
# See `Info.plist` beside this script for what goes in it and why.
#
# Runs on macOS. Everything it uses -- `sed`, `cp`, `mkdir`, `codesign` -- is in the base system.
# Nothing here can be built on macOS from the Linux host this is developed on, so the script could
# only ever be checked by someone else running it: that happened on 2026-12-20, and the bundle it
# produced launched from Finder with no Terminal window, before or after quitting. A correction to
# what this header used to say -- "**untested**, like every other macOS path here".
#
# `.github/workflows/tps_cbor_ide-release.yml` now calls this script and zips the result with
# `ditto`. That *job* has never run.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
crate_dir="$(dirname "$script_dir")"

binary="${1:-$crate_dir/target/release/cbor-ide}"

if [ ! -x "$binary" ]; then
    echo "bundle.sh: no executable at $binary" >&2
    echo "           build it first: CFLAGS=-fno-lto CXXFLAGS=-fno-lto cargo build --release" >&2
    echo "           or pass the path to one: macos/bundle.sh target/debug/cbor-ide" >&2
    exit 1
fi

# Anchored, and the first match only: `^version = ` picks the `[package]` version and cannot match
# a dependency's `version = "..."`, which is always indented or inline inside a table.
version="$(grep -m1 '^version = ' "$crate_dir/Cargo.toml" | sed 's/^version = "\(.*\)"$/\1/')"
if [ -z "$version" ]; then
    echo "bundle.sh: no \`version\` found in $crate_dir/Cargo.toml" >&2
    exit 1
fi

app="$(dirname "$binary")/CBOR IDE.app"

# Replaced rather than updated: a stale file left inside a bundle from a previous layout is the
# kind of thing that only shows up as a launch failure.
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

cp "$binary" "$app/Contents/MacOS/cbor-ide"
sed "s/@VERSION@/$version/g" "$script_dir/Info.plist" > "$app/Contents/Info.plist"

# Eight bytes of tradition. LaunchServices reads `Info.plist` and does not need this, but some
# older tooling looks for it and it costs nothing.
printf 'APPL????' > "$app/Contents/PkgInfo"

# Ad-hoc signature. `cargo` already ad-hoc signs the executable on Apple Silicon -- an unsigned
# arm64 binary will not run at all -- and copying it preserves that, so this is about the *bundle*:
# a signed bundle is what lets macOS keep one identity for it across rebuilds, which is what the
# "accept incoming network connections" and accessibility prompts are keyed on.
if command -v codesign > /dev/null 2>&1; then
    codesign --force --sign - "$app"
else
    echo "bundle.sh: codesign not found; the bundle is unsigned" >&2
fi

# Finder caches a bundle's metadata by modification date, so a rebuilt bundle can keep showing the
# previous name or version until something touches it.
touch "$app"

echo "built $app ($version)"
