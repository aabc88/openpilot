#!/usr/bin/env bash
set -uo pipefail

DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" >/dev/null && pwd -P )"
cd "$DIR" || exit 1

if [[ ${1:-} == "--check-services" || ${1:-} == "--verify-package" ]]; then
  if [[ -x "$DIR/rust/bin/openpilot-launch" ]]; then
    export USBGPU_NATIVE_WORKER="${USBGPU_NATIVE_WORKER:-1}"
    exec "$DIR/rust/bin/openpilot-launch" --root "$DIR" "$@"
  fi
  echo "100% Rust runtime is not installed at $DIR/rust/bin/openpilot-launch" >&2
  exit 1
fi

is_comma4_agnos208=0
if [[ -f /AGNOS ]] && grep -aq 'comma mici' /sys/firmware/devicetree/base/model 2>/dev/null &&
   [[ -r /VERSION && "$(tr -d ' \t\r\n' < /VERSION 2>/dev/null)" == "20.8" ]]; then
  is_comma4_agnos208=1
fi

start_jetlink_usb() {
  local params_dir="$1"
  local jetlink_usb="$params_dir/SsikssikJetlinkUSB"
  if [[ ! -e "$jetlink_usb" ]]; then
    jetlink_usb="$params_dir/SsikJetlinkUSB"
  fi
  if [[ -r "$jetlink_usb" && "$(< "$jetlink_usb")" == "1" ]] &&
     [[ -f "$DIR/jetlink/comma/jetlink-root.sh" ]]; then
    sudo -n bash "$DIR/jetlink/comma/jetlink-root.sh" boot "$jetlink_usb" &
  fi
}

prepare_agnos_device() {
  ln -sfn "$DIR" /data/pythonpath 2>/dev/null || true
  sudo -n rm -f /data/etc/NetworkManager/system-connections/*.nmmeta >/dev/null 2>&1 || true
  sudo -n abctl --set_success >/dev/null 2>&1 || true
  sudo -n chgrp gpu /dev/adsprpc-smd /dev/ion /dev/kgsl-3d0 >/dev/null 2>&1 || true
  sudo -n chmod 660 /dev/adsprpc-smd /dev/ion /dev/kgsl-3d0 >/dev/null 2>&1 || true
  export AGNOS_UPDATE_CONFIRMATION_FILE="${AGNOS_UPDATE_CONFIRMATION_FILE:-/data/agnos-update-confirmed}"
  if [[ $is_comma4_agnos208 == 1 ]]; then
    rm -f "$AGNOS_UPDATE_CONFIRMATION_FILE" >/dev/null 2>&1 || true
  fi

  if [[ -d /data/params/d ]]; then
    if [[ ! -f /data/params/d/GithubSshKeys && -r /usr/comma/setup_keys ]]; then
      echo -n openpilot > /data/params/d/GithubUsername 2>/dev/null || true
      cat /usr/comma/setup_keys > /data/params/d/GithubSshKeys 2>/dev/null || true
    fi
    if [[ "$(cat /data/params/d/SshEnabled 2>/dev/null)" != "1" ]]; then
      echo -n 1 > /data/params/d/SshEnabled 2>/dev/null || true
    fi
    if [[ $is_comma4_agnos208 == 1 ]]; then
      start_jetlink_usb /data/params/d
    fi
  fi
}

bootstrap_rust_runtime() {
  local head dl_root base tmp rel_json asset_tag asset gz_sha bin_sha
  head="$(git -C "$DIR" rev-parse --verify HEAD 2>/dev/null || true)"
  if [[ ! $head =~ ^[0-9a-f]{40}$ ]]; then
    echo "Cannot bootstrap 100% Rust runtime: invalid Git HEAD at $DIR" >&2
    return 1
  fi
  dl_root="https://github.com/ssikssik/ssikssik-pilot/releases/download"
  base="${dl_root}/runtime-${head}"
  tmp="$(mktemp -d /tmp/ssikssik-rust-bootstrap.XXXXXXXX)" || return 1
  trap 'rm -rf -- "$tmp"' RETURN
  rel_json="$tmp/runtime-release.json"
  echo "Bootstrapping verified 100% Rust runtime for ${head:0:12}..."
  if ! curl --proto '=https' --proto-redir '=https' -fLsS --connect-timeout 15 --max-time 60 \
      "${base}/runtime-release.json" -o "$rel_json"; then
    echo "Runtime release ${base}/runtime-release.json not available yet." >&2
    return 1
  fi
  read -r asset_tag asset gz_sha bin_sha < <(python3 - "$rel_json" "$head" <<'PY'
import json, re, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
head = sys.argv[2]
info = (d.get("delta_files") or {}).get("rust/bin/openpilot-runtime-install") or {}
tag = info.get("release_tag") or f"runtime-{head}"
asset = info.get("asset", "")
gz_sha = info.get("gz_sha256", "")
bin_sha = info.get("sha256", "")
if not (isinstance(tag, str) and re.fullmatch(r"runtime-[A-Za-z0-9._-]+", tag)
        and ".." not in tag and len(tag) <= 128
        and isinstance(asset, str) and re.fullmatch(r"[A-Za-z0-9._-]+\.gz", asset)
        and ".." not in asset and len(asset) <= 160
        and isinstance(gz_sha, str) and re.fullmatch(r"[0-9a-f]{64}", gz_sha)
        and isinstance(bin_sha, str) and re.fullmatch(r"[0-9a-f]{64}", bin_sha)):
  raise SystemExit(1)
print(tag, asset, gz_sha, bin_sha)
PY
  ) || { echo "runtime-release.json missing valid openpilot-runtime-install delta entry" >&2; return 1; }
  if ! curl --proto '=https' --proto-redir '=https' -fLsS --connect-timeout 15 --max-time 300 \
      "${dl_root}/${asset_tag}/${asset}" -o "$tmp/installer.gz"; then
    return 1
  fi
  echo "${gz_sha}  $tmp/installer.gz" | sha256sum -c - >/dev/null || return 1
  gzip -dc "$tmp/installer.gz" > "$tmp/openpilot-runtime-install" || return 1
  echo "${bin_sha}  $tmp/openpilot-runtime-install" | sha256sum -c - >/dev/null || return 1
  chmod 755 "$tmp/openpilot-runtime-install"

  local -a reuse_args=()
  if [[ -d /data/ssikssik-rust-100/app/rust/bin ]]; then
    reuse_args+=(--reuse-from /data/ssikssik-rust-100/app)
  fi
  "$tmp/openpilot-runtime-install" --root "$DIR" "${reuse_args[@]}"
}

if [[ "${SSIKSSIK_RUST_ALLOW_PYTHON:-0}" != "1" ]] &&
   [[ $is_comma4_agnos208 == 1 || ( ! -f /AGNOS && -x "$DIR/rust/bin/openpilot-launch" && ( -f "$DIR/rust/runtime-manifest.json" || -f "$DIR/rust/.device-built" || -f "$DIR/rust/.device-build-pending" ) ) ]]; then
  if [[ -f /AGNOS ]]; then
    prepare_agnos_device
  fi
  if [[ -f "$DIR/rust/tools/ssikssik_device_build.sh" ]]; then
    head_sha="$(git -C "$DIR" rev-parse --verify HEAD 2>/dev/null || true)"
    if [[ -f "$DIR/rust/.device-build-pending" ]] ||
       [[ -f "$DIR/rust/.device-built" && -n $head_sha && "$(< "$DIR/rust/.device-built")" != "$head_sha" ]]; then
      bash "$DIR/rust/tools/ssikssik_device_build.sh" --boot || true
    fi
  fi
  while [[ ! -x "$DIR/rust/bin/openpilot-launch" || ( ! -f "$DIR/rust/runtime-manifest.json" && ! -f "$DIR/rust/.device-built" ) ]]; do
    if [[ "${SSIKSSIK_DEVICE_BUILD:-0}" != "1" ]] && bootstrap_rust_runtime; then
      break
    fi
    if [[ -f "$DIR/rust/tools/ssikssik_device_build.sh" && ( "${SSIKSSIK_DEVICE_BUILD:-0}" == "1" || -x /data/openpilot-build/sdk/rust/bin/cargo ) ]]; then
      if bash "$DIR/rust/tools/ssikssik_device_build.sh" --boot; then
        break
      fi
    fi
    echo "100% Rust runtime is required on ssikssik-rust; retrying in 15s (set SSIKSSIK_RUST_ALLOW_PYTHON=1 to override)." >&2
    sleep 15
  done
  # One locally enrolled device only. The worker verifies its hardware and
  # stable offroad state, and owns no manager or repository lock.
  if [ -f /data/ssikssik-private-archive/owner.sha256 ] && [ -f "$DIR/tools/ssikssik_private_archive/worker.py" ]; then
    (
      exec 9>&-
      unset CARROT_BOOT_LOCK_FD CARROT_BOOT_LOCK_SOCKET
      cd "$DIR" || exit 1
      export PYTHONPATH="$DIR/pydeps:$DIR${PYTHONPATH:+:$PYTHONPATH}"
      exec nice -n 15 python3 -B -m tools.ssikssik_private_archive.worker
    ) >> /tmp/ssikssik-private-archive.log 2>&1 &
  fi
  export USBGPU_NATIVE_WORKER="${USBGPU_NATIVE_WORKER:-1}"
  exec "$DIR/rust/bin/openpilot-launch" --root "$DIR"
fi

exec ./launch_chffrplus.sh
