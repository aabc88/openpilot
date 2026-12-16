#!/usr/bin/env bash
# Helper for a separately staged, standalone-power trial only. Never arms
# itself. The one-shot /data/continue.sh supplies the staging path and the
# SHA-256 of the previous boot script pinned when the wrapper was generated.
set -euo pipefail

trial_verified() {
  [[ -f $1 && -x $1 && ! -L $1 && $(sha256sum -- "$1" | cut -d' ' -f1) == "$2" ]]
}

trial_record() {
  printf '%s %s\n' "$(cut -d' ' -f1 /proc/uptime)" "$1" >>trial.log
  sync -f trial.log
}

trial_inputs_valid() {
  local boot=$1 armed line file
  [[ -f armed-boot && ! -L armed-boot && -f trial.sha256 && ! -L trial.sha256 &&
     -x ssikssik_bench && ! -e samples.jsonl && ! -L samples.jsonl &&
     ! -e trial.log && ! -L trial.log ]] || return 1
  IFS= read -r armed <armed-boot || return 1
  [[ $boot =~ ^[0-9a-f]{64}$ && $armed =~ ^[0-9a-f]{64}$ && $armed != "$boot" ]] || return 1
  cmp -s armed-boot <(printf '%s\n' "$armed") || return 1

  # Only hash regular files in this staging directory. Never follow links,
  # wait for a FIFO, or accept two receipts for the same worker.
  local -A listed=()
  local pattern='^[[:xdigit:]]{64}  ([a-zA-Z0-9_][a-zA-Z0-9_.-]*)$'
  while IFS= read -r line || [[ -n $line ]]; do
    [[ $line =~ $pattern ]] || return 1
    file=${BASH_REMATCH[1]}
    [[ -f $file && -s $file && ! -L $file && ! ${listed[$file]+present} ]] || return 1
    listed[$file]=1
  done <trial.sha256
  for file in block mount-app launch-app ssikssik_bench; do
    [[ ${listed[$file]+present} ]] || return 1
  done
  sha256sum --strict --status -c -- trial.sha256
}

ssikssik_trial_once() {
  local data=$1 base=$2 boot=$3 expected=$4
  cd -- "$base"
  # Two invocations may both have read the one-shot selector before it
  # was restored. Only its owner may start a manager or schedule a return.
  local lock locked=0
  exec {lock}<.
  if flock -n -E 75 "$lock"; then
    locked=1
  elif [[ $? == 75 ]]; then
    exec {lock}<&-
    return 0
  fi
  if trial_verified "$data/continue.sh" "$expected"; then
    exec {lock}<&-
    return 0
  fi
  # 'previous' is a hard link made before installing the one-shot script.
  # Restore before inspecting the package, starting a worker or waiting on IPC.
  local source=previous
  if ! trial_verified previous "$expected"; then
    if ! trial_verified original "$expected"; then
      exec {lock}<&-
      return 1
    fi
    source=original
  fi
  if [[ $source != previous ]] || ! mv -Tf -- previous "$data/continue.sh"; then
    # A failed rename must not leave the one-shot selected for the next boot.
    # Retry from a verified copy on the destination filesystem. Never start
    # the trial after recovery, even if the copy succeeds.
    if ! trial_verified "$source" "$expected"; then
      exec {lock}<&-
      return 1
    fi
    local recovery
    if recovery=$(mktemp "$data/.ssikssik-restore.XXXXXXXX"); then
      if cp -p -- "$source" "$recovery" && trial_verified "$recovery" "$expected" &&
         mv -Tf -- "$recovery" "$data/continue.sh"; then
        sync -f "$data"
        if ! trial_verified "$data/continue.sh" "$expected"; then
          exec {lock}<&-
          return 1
        fi
        exec {lock}<&-
        exec "$data/continue.sh"
      fi
      rm -f -- "$recovery"
    fi
    # Disk still unwritable. Only the current boot can be recovered.
    if ! trial_verified "$source" "$expected"; then
      exec {lock}<&-
      return 1
    fi
    exec {lock}<&-
    exec "./$source"
  fi
  sync -f "$data"
  if ! trial_verified "$data/continue.sh" "$expected"; then
    exec {lock}<&-
    return 1
  fi
  if ! trial_verified original "$expected"; then
    exec {lock}<&-
    exec "$data/continue.sh"
  fi
  if [[ $locked != 1 || -e "$data/__system_reset__" || -L "$data/__system_reset__" ||
        -e "$data/safe_staging" || -L "$data/safe_staging" ]] ||
     ! trial_inputs_valid "$boot"; then
    exec {lock}<&-
    exec "$data/continue.sh"
  fi
  local worker BLOCK
  BLOCK=$(cat block)
  for worker in pandad _pandad card obdd controlsd selfdrived ssikssik_bt2 jetlinkd; do
    if [[ ",$BLOCK," != *",$worker,"* ]]; then
      exec {lock}<&-
      exec "$data/continue.sh"
    fi
  done
  # Independent of SSH and of the trial's private network. A failed monitor,
  # hang or early exit cannot cancel the return. Never run two managers.
  if ! sudo -n systemd-run --quiet --unit=ssikssik-c4-return --on-active=180s \
    --timer-property=AccuracySec=1s /usr/bin/systemctl reboot; then
    exec {lock}<&-
    exec "$data/continue.sh"
  fi
  export NOBOARD=1 BLOCK
  umask 077
  trial_record default-restored-return-armed
  ./ssikssik_bench --idle "$base/samples.jsonl" &
  local observer=$!
  if sudo -n -E unshare --mount --propagation private --net /bin/bash "$base/mount-app"; then
    trial_record launcher-exited
  else
    trial_record launcher-failed
  fi
  if wait "$observer"; then trial_record observation-complete; else trial_record observation-failed; fi
  # Stay owned by this boot's service until the independent timer fires.
  # An early return to the service could relaunch the default manager here.
  sleep 185
  exec {lock}<&-
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  [[ $# == 2 && "$1" =~ ^/data/ssikssik-install-[A-Za-z0-9]+$ && -d "$1" && ! -L "$1" && "$2" =~ ^[0-9a-f]{64}$ ]]
  [[ -f /TICI && -f /AGNOS ]]
  [[ /data/continue.sh -ef "$1/once" ]] || cmp -s -- /data/continue.sh "$1/once"
  ssikssik_trial_once /data "$1" "$(sha256sum -- /proc/sys/kernel/random/boot_id | cut -d' ' -f1)" "$2"
fi
