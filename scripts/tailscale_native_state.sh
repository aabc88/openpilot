#!/usr/bin/env bash
# AGNOS mounts /var as tmpfs. Keep the packaged unit and its options, but back
# its unmodified StateDirectory with /data. Never displace a second identity.
native_state_is_pristine() (
  local dir="$1" entry
  shopt -s nullglob dotglob
  for entry in "$dir"/*; do
    [[ -f "$entry" && ! -L "$entry" ]] || return 1
    case "${entry##*/}" in
      tailscaled.state) cmp -s "$entry" <(printf '{}') || return 1 ;;
      tailscaled.log.conf|tailscaled.log1.txt|tailscaled.log2.txt) ;;
      *) return 1 ;;
    esac
  done
)

prepare_native_state() (
  local unit="$1" live=/var/lib/tailscale saved="$managed_dir/native-state"
  local expected dropins envfile=/etc/default/tailscaled active pid stage= restart=0 cli status i
  local check_path=/var/lib
  [[ "$unit" == tailscaled.service && ! -L "$live" && ! "$live" -ef "$saved" ]] || return 0
  [[ ! -d "$live" ]] || check_path="$live"
  [[ "$(findmnt -n -o TARGET,FSTYPE -T "$check_path" --raw)" == '/var tmpfs' ]] || return 0

  expected='argv[]=/usr/sbin/tailscaled --state=/var/lib/tailscale/tailscaled.state --socket=/run/tailscale/tailscaled.sock --port=${PORT} $FLAGS ;'
  [[ "$(systemctl show -p ExecStart --value "$unit")" == *"$expected"* ]] || return 0
  dropins="$(systemctl show -p DropInPaths --value "$unit")" || return 0
  [[ -z "$dropins" || "$dropins" == /usr/lib/systemd/system/service.d/background.conf ]] || return 0
  # Some packaged installs override the state, config or other flags here.
  [[ -f "$envfile" && -z "$(grep -Ev "^[[:space:]]*(#.*|PORT=[0-9\"']+|FLAGS=(\"\"|'')?)[[:space:]]*$|^[[:space:]]*$" "$envfile")" ]] || return 0
  [[ ! -L "$managed_dir" && ! -L "$saved" ]] || return 1
  [[ -d "$managed_dir" ]] || mkdir -m 0755 -- "$managed_dir" || return 1
  [[ "$(stat -c %u "$managed_dir")" == 0 ]] && (( (8#$(stat -c %a "$managed_dir") & 022) == 0 )) || return 1
  exec 8<"$managed_dir" && flock -x 8 || return 1
  if [[ -e "$saved" ]]; then
    [[ -d "$saved" && "$(stat -c %u:%a "$saved")" == 0:700 ]] || return 1
    if ! native_state_is_pristine "$live"; then
      echo "Keeping existing native Tailscale state; persistent and live directories differ." >&2
      return 0
    fi
  fi

  active="$(systemctl show -p ActiveState --value "$unit")" || return 1
  pid="$(systemctl show -p MainPID --value "$unit")" || return 1
  case "$active" in
    active|activating)
      [[ "$pid" =~ ^[1-9][0-9]*$ && "$(pgrep -x tailscaled)" == "$pid" ]] || return 0
      if [[ -d "$saved" ]]; then
        cli="$(find_binary tailscale)" || return 0
        for ((i=0; i<4; i++)); do
          status="$(timeout 3 "$cli" status --json --peers=false 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["BackendState"])' 2>/dev/null)"
          [[ "$status" == NeedsLogin ]] && break
          [[ -z "$status" || "$status" == NoState || "$status" == Starting ]] || return 0
          sleep 1
        done
        [[ "$status" == NeedsLogin ]] || return 0
      fi
      restart=1 ;;
    inactive|failed) pgrep -x tailscaled >/dev/null && return 0 ;;
    *) return 0 ;;
  esac

  # Quiesce the writer before copying or confirming its store is still unused.
  trap '[[ -z "$stage" ]] || rm -rf -- "$stage"; if ((restart)); then systemctl start "$unit" || exit 1; fi' EXIT
  if ((restart)); then systemctl stop "$unit" || return 1; fi
  [[ -d "$live" ]] || mkdir -m 0700 -- "$live" || return 1
  if [[ ! -d "$saved" ]]; then
    stage="$(mktemp -d "$managed_dir/.native.XXXXXXXX")" || return 1
    cp -a -- "$live/." "$stage/" && chmod 0700 "$stage" && mv -T -- "$stage" "$saved" || return 1
    stage=
  elif ! native_state_is_pristine "$live"; then
    echo "Native Tailscale acquired state during startup; leaving it in place." >&2
    return 0
  fi
  mount --bind "$saved" "$live"
)
