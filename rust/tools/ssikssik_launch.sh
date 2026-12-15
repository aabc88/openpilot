#!/usr/bin/env bash
# Standalone packages only. Never start the checkout's Python watchdog or manager.
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$root"
if [[ ! -f rust/runtime-manifest.json || -e rust/.device-built || -L rust/.device-built ]]; then
  echo 'Expected a standalone ssikssik Rust package' >&2
  exit 1
fi
if [[ $# == 1 && $1 == --check-services ]]; then
  exec ./rust/bin/openpilot-launch --root "$root" --check-services
fi
if [[ $# != 0 || ${SSIKSSIK_RUST:-} != full ]]; then
  echo 'Use --check-services for inspection. Full startup requires SSIKSSIK_RUST=full.' >&2
  exit 2
fi
# Standalone packages contain only the native eGPU worker.
export USBGPU_NATIVE_WORKER=1
exec ./rust/bin/openpilot-launch --root "$root"
