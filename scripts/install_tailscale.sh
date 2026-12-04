#!/usr/bin/env bash
# Install the pinned upstream ARM64 binaries on AGNOS's persistent data partition.
set -eu

install_root=/data/carrot-tailscale
release=tailscale_1.106.4_arm64
sha256=60f9338104b1fef6cb1a9bfc2343ada46af245f31ec725851df267b8fa4d987d

trusted_path() {
  local mode
  [[ ! -L "$1" && $(stat -c %u -- "$1") == 0 ]] || return 1
  mode=$(stat -c %a -- "$1") && (( (8#$mode & 022) == 0 ))
}

[[ $EUID == 0 ]] || { echo "Tailscale installation requires root" >&2; exit 1; }
if [[ ! -d "$install_root" ]]; then
  mkdir -m 0755 -- "$install_root" || [[ -d "$install_root" ]]
fi
trusted_path "$install_root" || { echo "Unsafe Tailscale installation directory" >&2; exit 1; }
cd -- "$install_root"
exec 8<.
flock -x 8

if [[ -e bin || -L bin ]]; then
  if [[ -d bin ]] && trusted_path bin; then
    for file in bin/tailscale bin/tailscaled; do
      [[ -f "$file" && -x "$file" ]] && trusted_path "$file" || {
        echo "Existing Tailscale installation is incomplete or unsafe" >&2; exit 1;
      }
    done
    exit 0
  fi
  echo "Existing Tailscale bin path is not a trusted directory" >&2
  exit 1
fi

stage=$(mktemp -d .install.XXXXXXXXXX)
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --connect-timeout 10 --max-time 120 --output "$stage/archive.tgz" "https://pkgs.tailscale.com/stable/$release.tgz"
printf '%s  %s\n' "$sha256" "$stage/archive.tgz" | sha256sum --check --status
mkdir -m 0755 -- "$stage/bin"
tar --extract --gzip --file "$stage/archive.tgz" --directory "$stage/bin" --strip-components=1 --no-same-owner \
  "$release/tailscale" "$release/tailscaled"
chmod 0755 "$stage/bin/tailscale" "$stage/bin/tailscaled"
mv -nT -- "$stage/bin" bin
[[ ! -d "$stage/bin" ]]
