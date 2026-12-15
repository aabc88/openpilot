#!/usr/bin/env bash
# Helper for a separately staged, standalone-power trial only. Never arms
# itself. The one-shot /data/continue.sh supplies the staging path and the
# SHA-256 of the previous boot script pinned when the wrapper was generated.
set -euo pipefail

trial_verified() {
  [[ -f $1 && -x $1 && ! -L $1 && $(sha256sum "$1" | cut -d' ' -f1) == "$2" ]]
}

trial_record() {
  printf '%s %s\n' "$(cut -d' ' -f1 /proc/uptime)" "$1" >>trial.log
  sync -f trial.log
}

ssikssik_trial_once() {
  local data=$1 base=$2 boot=$3 expected=$4
  cd -- "$base"
  # 'previous' is a hard link made before installing the one-shot script.
  # Restore before inspecting the package, starting a worker or waiting on IPC.
  if ! trial_verified previous "$expected"; then
    # Recover the boot selector even when the staged hard link is damaged.
    trial_verified original "$expected" || return 1
    local recovery
    recovery=$(mktemp "$data/.ssikssik-restore.XXXXXXXX")
    cp -p -- original "$recovery"
    mv -Tf -- "$recovery" "$data/continue.sh"
    sync -f "$data"
    exec "$data/continue.sh"
  fi
  if ! mv -Tf -- previous "$data/continue.sh"; then exec ./previous; fi
  sync -f "$data"
  trial_verified "$data/continue.sh" "$expected" || return 1
  trial_verified original "$expected" || exec "$data/continue.sh"
  if [[ ! -s armed-boot || "$(cat armed-boot)" == "$boot" ||
        -e "$data/__system_reset__" || -e "$data/safe_staging" ||
        ! -x ssikssik_bench || ! -f mount-app || -e samples.jsonl || ! -s trial.sha256 ]] ||
     ! sha256sum --strict --status -c trial.sha256; then
    exec "$data/continue.sh"
  fi
  local file worker
  for file in block mount-app launch-app ssikssik_bench; do
    if [[ -L $file ]] || ! grep -Eq "^[[:xdigit:]]{64}  ${file}$" trial.sha256; then
      exec "$data/continue.sh"
    fi
  done
  local BLOCK
  BLOCK=$(cat block)
  for worker in pandad _pandad card obdd controlsd selfdrived ssikssik_bt2 jetlinkd; do
    if [[ ",$BLOCK," != *",$worker,"* ]]; then exec "$data/continue.sh"; fi
  done
  if [[ -e trial.log ]]; then
    exec "$data/continue.sh"
  fi
  # Independent of SSH and of the trial's private network. A failed monitor,
  # hang or early exit cannot cancel the return. Never run two managers.
  if ! sudo -n systemd-run --quiet --unit=ssikssik-c4-return --on-active=180s \
    --timer-property=AccuracySec=1s /usr/bin/systemctl reboot; then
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
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  [[ $# == 2 && "$1" =~ ^/data/ssikssik-install-[A-Za-z0-9]+$ && ! -L "$1" && "$2" =~ ^[0-9a-f]{64}$ ]]
  [[ -f /TICI && -f /AGNOS ]]
  [[ /data/continue.sh -ef "$1/once" ]] || cmp -s /data/continue.sh "$1/once"
  ssikssik_trial_once /data "$1" "$(sha256sum /proc/sys/kernel/random/boot_id | cut -d' ' -f1)" "$2"
fi
