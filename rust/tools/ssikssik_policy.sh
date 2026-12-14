#!/usr/bin/env bash
# Reuse the existing C4 SDK. No network, hardware access or installation.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -sm) == "Linux aarch64" ]] || { echo "AArch64 Linux required" >&2; exit 1; }
store=${OPENPILOT_BUILD_STORE:-"$HOME/.cache/ssikssik-rust"}
compiler="$store/sdk/rust/bin/rustc"
out="$store/target/aarch64-unknown-linux-gnu/release"
mkdir -p "$out"
source_file=rust/crates/modeld/src/ssikssik_policy.rs
flags=(--edition 2021 --target aarch64-unknown-linux-gnu -D warnings -C opt-level=3)
"$compiler" "${flags[@]}" --test "$source_file" -o "$out/ssikssik-policy-tests"
"$out/ssikssik-policy-tests"
"$compiler" "${flags[@]}" --crate-type cdylib -C panic=abort -C strip=symbols "$source_file" -o "$out/libssikssik_policy.so"
sha256sum "$out/libssikssik_policy.so"
