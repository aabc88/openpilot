#!/usr/bin/env bash
# Run by systemd on AGNOS. The OS root and /var are not persistent install locations.

managed_dir=/data/carrot-tailscale
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The launcher is privileged. Only use binaries installed by root or AGNOS's
# device administrator, including the directories resolving a standalone path.
trusted_binary() {
  local path owner mode
  [[ -f "$1" && -x "$1" ]] || return 1
  path="$(realpath -e "$1")" || return 1
  while [[ "$path" != / ]]; do
    read -r owner mode < <(stat -Lc '%U %a' "$path") || return 1
    [[ "$owner" == root || "$owner" == comma ]] && (( (8#$mode & 022) == 0 )) || return 1
    [[ "$path" == /data ]] && break
    path="${path%/*}"
    [[ -n "$path" ]] || break
  done
}

find_binary() {
  local name="$1" path pid daemon
  for path in "$(command -v "$name")" "/data/tailscale/$name" "/data/tailscale/bin/$name" "$managed_dir/bin/$name"; do
    if trusted_binary "$path"; then
      realpath -e "$path"
      return
    fi
  done
  # A custom AGNOS service can run the official static pair from a versioned directory.
  if [[ "$name" == tailscale ]]; then
    while read -r pid; do
      daemon="$(readlink -e "/proc/$pid/exe")" || continue
      [[ "${daemon##*/}" == tailscaled ]] && trusted_binary "$daemon" || continue
      path="${daemon%/*}/tailscale"
      if trusted_binary "$path"; then
        realpath -e "$path"
        return
      fi
    done < <(pgrep -u root -x tailscaled)
  fi
  return 1
}

standalone_state() {
  local file found=
  for file in /data/tailscale/tailscaled.state /data/tailscale/state/tailscaled.state \
              /data/tailscale-state/tailscaled.state /data/persist/tailscale/tailscaled.state \
              /data/var/lib/tailscale/tailscaled.state /data/tailscaled.state \
              /var/lib/tailscale/tailscaled.state "$managed_dir/state/tailscaled.state"; do
    [[ -f "$file" ]] || continue
    if [[ -n "$found" && ! "$found" -ef "$file" ]]; then
      echo "Multiple standalone Tailscale identities found; configure tailscaled.service with the intended state." >&2
      return 1
    fi
    found="$file"
  done
  echo "${found:-$managed_dir/state/tailscaled.state}"
}

resume_if_stopped() {
  local cli state i
  cli="$(find_binary tailscale)" || return 0
  for ((i=0; i<15; i++)); do
    # The daemon can start before Wi-Fi. It handles reconnects itself once running.
    state="$(timeout 3 "$cli" status --json --peers=false 2>/dev/null |
             python3 -c 'import json,sys; print(json.load(sys.stdin).get("BackendState", ""))' 2>/dev/null)"
    case "$state" in
      Stopped) timeout 20 "$cli" up >/dev/null 2>&1; return ;;
      NeedsLogin) echo "Tailscale login required. In the device terminal run: sudo $cli up"; return 0 ;;
      Running|NeedsMachineAuth) return 0 ;;
    esac
    sleep 1
  done
}

use_existing_service() {
  local unit loaded
  for unit in tailscaled.service tailscale.service; do
    loaded="$(systemctl show --property=LoadState --value "$unit")"
    case "$loaded" in
      not-found) continue ;;
      masked) echo "Leaving masked $unit untouched."; return 0 ;;
      loaded)
        # Do not start a packaged daemon on top of a separate running install.
        if ! pgrep -x tailscaled >/dev/null || systemctl is-active --quiet "$unit"; then
          source "$script_dir/tailscale_native_state.sh" || return 2
          prepare_native_state "$unit" || return 2
          systemctl start "$unit" || return 2
        fi
        resume_if_stopped || return 2
        return 0 ;;
      *) echo "Cannot inspect $unit ($loaded)." >&2; return 2 ;;
    esac
  done
  if pgrep -x tailscaled >/dev/null; then
    resume_if_stopped || return 2
    return 0
  fi
  return 1
}

start_tailscale() {
  local rc state state_dir daemon
  use_existing_service && return 0
  rc=$?
  [[ $rc == 1 ]] || return "$rc"

  state="$(standalone_state)" || return 1
  if ! daemon="$(find_binary tailscaled)"; then
    /bin/bash "$script_dir/install_tailscale.sh" || return 1
    daemon="$managed_dir/bin/tailscaled"
    # Another installation may have finished starting while the package downloaded.
    use_existing_service && return 0
    rc=$?
    [[ $rc == 1 ]] || return "$rc"
  fi

  state_dir="$(dirname "$state")"
  if [[ "$state_dir" == /data || "$state" == "$managed_dir/state/tailscaled.state" ]]; then
    state_dir="$managed_dir/state"
    install -d -m 0700 "$state_dir" || return 1
  fi
  resume_if_stopped &
  exec "$daemon" --statedir="$state_dir" --state="$state"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  case "${1:-start}" in
    start) start_tailscale ;;
    login|status)
      cli="$(find_binary tailscale)" || {
        echo "Tailscale is not installed yet. Check: sudo journalctl -u carrot-tailscale -b -n 15" >&2
        exit 1
      }
      if [[ "$1" == login ]]; then exec "$cli" up; else exec "$cli" status; fi ;;
    *) echo "Usage: bash $0 [login|status]" >&2; exit 2 ;;
  esac
fi
