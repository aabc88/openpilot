#!/usr/bin/env bash
# Incremental on-device Rust builder for ssikssik-rust on comma 4 (AGNOS 20.8).
# Never writes to the root filesystem (/); all SDK, private GCC-13/LLVM-18,
# and Cargo incremental build caches stay under OPENPILOT_BUILD_STORE (/data/openpilot-build).
set -uo pipefail

root=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
cd "$root" || exit 1

boot_mode=0
setup_only=0
force_build=0
allow_onroad=0
custom_jobs=
selected_bins=()

usage() {
  cat >&2 <<'EOF'
usage: ssikssik_device_build.sh [--boot] [--setup-only] [--force] [--allow-onroad] [--jobs N] [--bin NAME]...
  --boot          Boot-time build mode (on-screen spinner + port 6999 recovery; skips if already built for HEAD)
  --setup-only    Download and verify SDK + private GCC-13/LLVM-18 under /data/openpilot-build without compiling
  --force         Rebuild even when rust/.device-built already matches HEAD
  --allow-onroad  Allow running while IsOnroad=1 (not recommended)
  --jobs N        Initial Cargo parallelism (default on AGNOS: retry ladder 4 3 2 1)
  --bin NAME      Build and install only the named binary (repeatable; preserves Cargo cache unification)
EOF
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --boot) boot_mode=1; shift ;;
    --setup-only) setup_only=1; shift ;;
    --force) force_build=1; shift ;;
    --allow-onroad) allow_onroad=1; shift ;;
    --jobs)
      [[ $# -ge 2 && $2 =~ ^[1-9][0-9]*$ ]] || usage
      custom_jobs=$2
      shift 2
      ;;
    --bin)
      [[ $# -ge 2 && $2 =~ ^[a-zA-Z0-9._-]+$ ]] || usage
      selected_bins+=("$2")
      shift 2
      ;;
    -h|--help) usage ;;
    *) usage ;;
  esac
done

[[ $(uname -sm) == "Linux aarch64" ]] || { echo "AArch64 Linux required" >&2; exit 1; }

manager_running() {
  if [[ -n ${SSIKSSIK_MANAGER_RUNNING_OVERRIDE:-} ]]; then
    [[ $SSIKSSIK_MANAGER_RUNNING_OVERRIDE == "1" ]]
    return
  fi
  if command -v pidof >/dev/null 2>&1 && pidof openpilot-manager >/dev/null 2>&1; then
    return 0
  fi
  local cmdline arg0
  for cmdline in /proc/[0-9]*/cmdline; do
    [[ -r $cmdline ]] || continue
    IFS= read -r -d '' arg0 < "$cmdline" 2>/dev/null || continue
    case "${arg0##*/}" in
      openpilot-manager) return 0 ;;
    esac
  done
  return 1
}

stale_onroad_ignored=0
check_onroad_guard() {
  local param_path=${SSIKSSIK_ONROAD_PARAM:-/data/params/d/IsOnroad}
  stale_onroad_ignored=0
  if [[ $allow_onroad == 0 && -r $param_path && $(cat "$param_path" 2>/dev/null || echo 0) == "1" ]]; then
    # IsOnroad is persistent across reboots until openpilot-manager starts and clears it.
    # During --boot pre-manager builds, ignore a stale IsOnroad=1 only when manager is not running.
    if [[ $boot_mode == 1 ]] && ! manager_running; then
      stale_onroad_ignored=1
      return 0
    fi
    echo "Refusing on-device build while IsOnroad=1 (park the vehicle first)." >&2
    return 1
  fi
  return 0
}

check_onroad_guard || exit 1

head=$(git rev-parse --verify HEAD 2>/dev/null) || { echo "Invalid Git checkout at $root" >&2; exit 1; }
stamp="$root/rust/.device-built"
pending_stamp="$root/rust/.device-build-pending"

if [[ $setup_only == 0 && $force_build == 0 && ${#selected_bins[@]} == 0 ]]; then
  if [[ ! -f $pending_stamp && -x $root/rust/bin/openpilot-launch && -f $stamp && $(<"$stamp") == "$head" ]]; then
    exit 0
  fi
fi

store=${OPENPILOT_BUILD_STORE:-/data/openpilot-build}
mkdir -p "$store" || exit 1
store=$(CDPATH= cd -- "$store" && pwd -P) || exit 1

exec 8>"$store/build.lock"
if ! flock -n 8; then
  echo "Another on-device build is already running ($store/build.lock)." >&2
  exit 1
fi

log=$store/build.log
: > "$log"
uptime_s() { cut -d. -f1 /proc/uptime; }
started=$(uptime_s)

# Helper binaries may live under rust/bin (symlink or dir) or fallback active package.
helper_bin() {
  local name=$1
  if [[ -x "$root/rust/bin/$name" ]]; then
    printf '%s\n' "$root/rust/bin/$name"
  elif [[ -x "$root/rust/.runtime-active/rust/bin/$name" ]]; then
    printf '%s\n' "$root/rust/.runtime-active/rust/bin/$name"
  fi
}

ui=
feeder=
recovery=
status_file=$store/spinner.status
x264_stage=
cpu_boosted=0
clocks_pid=
clocks_fifo=
clocks_fd_open=0

set_cpu_limit() {
  [[ -f /AGNOS ]] || return 0
  local policy limit
  for policy in 0 4; do
    policy=/sys/devices/system/cpu/cpufreq/policy$policy
    [[ -r "$policy/cpuinfo_max_freq" ]] || continue
    limit=$1
    [[ $limit == max ]] && limit=$(<"$policy/cpuinfo_max_freq")
    echo "$limit" | sudo -n tee "$policy/scaling_max_freq" >/dev/null 2>&1 || true
  done
}

start_boot_clocks() {
  [[ -f /AGNOS || "${SSIKSSIK_BOOT_CLOCKS_TEST:-0}" == "1" ]] || return 0
  local launch_bin
  launch_bin=$(helper_bin openpilot-launch)
  if [[ -n $launch_bin ]] && "$launch_bin" --help 2>&1 | grep -q -- '--boot-clocks'; then
    clocks_fifo=$store/boot-clocks.fifo
    rm -f "$clocks_fifo" && mkfifo "$clocks_fifo" || return 0
    # Open O_RDWR on FD 6 first so the child open(O_RDONLY) and parent open(O_WRONLY)
    # on FD 7 never block; closing FD 6 leaves FD 7 as the sole writer so child gets EOF
    # immediately on cleanup or crash, while preserving FD 8 ($store/build.lock).
    exec 6<> "$clocks_fifo"
    LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
      "$launch_bin" --boot-clocks --root "$root" < "$clocks_fifo" 6>&- 8>&- >> "$log" 2>&1 &
    clocks_pid=$!
    exec 7> "$clocks_fifo"
    exec 6>&-
    clocks_fd_open=1
    return 0
  fi
  # Fallback for older seed launchers lacking --boot-clocks.
  if [[ -f /AGNOS ]]; then
    local core
    for core in 4 5 6 7; do
      if [[ -w "/sys/devices/system/cpu/cpu$core/online" ]] || sudo -n true >/dev/null 2>&1; then
        echo 1 | sudo -n tee "/sys/devices/system/cpu/cpu$core/online" >/dev/null 2>&1 || true
      fi
    done
    set_cpu_limit max
    cpu_boosted=1
  fi
}

cleanup_all() {
  if [[ -n ${x264_stage:-} ]]; then
    rm -rf -- "$x264_stage"
    x264_stage=
  fi
  if [[ $clocks_fd_open == 1 ]]; then
    exec 7>&- 2>/dev/null || true
    clocks_fd_open=0
  fi
  if [[ -n ${clocks_pid:-} ]]; then
    local i
    for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
      kill -0 "$clocks_pid" 2>/dev/null || break
      sleep 0.1
    done
    if kill -0 "$clocks_pid" 2>/dev/null; then
      kill -TERM "$clocks_pid" 2>/dev/null || true
      sleep 0.2
    fi
    wait "$clocks_pid" 2>/dev/null || true
    clocks_pid=
  fi
  if [[ -n ${clocks_fifo:-} ]]; then
    rm -f "$clocks_fifo" 2>/dev/null || true
    clocks_fifo=
  fi
  if [[ $cpu_boosted == 1 ]]; then
    set_cpu_limit 1689600
    cpu_boosted=0
  fi
  [[ -n $feeder ]] && kill "$feeder" 2>/dev/null || true
  [[ -n $ui ]] && kill "$ui" 2>/dev/null || true
  [[ -n $recovery ]] && kill "$recovery" 2>/dev/null || true
  ui=
  feeder=
  recovery=
}
trap cleanup_all EXIT

start_ui() {
  [[ $boot_mode == 1 ]] || return 0
  local spinner_bin recovery_bin fifo
  spinner_bin=$(helper_bin openpilot-spinner)
  if [[ -z $ui && -n $spinner_bin ]]; then
    fifo=$store/spinner.fifo
    rm -f "$fifo" && mkfifo "$fifo" || return 0
    : > "$status_file"
    LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
      "$spinner_bin" --source-root "$root" --build < "$fifo" 7>&- 8>&- >> "$log" 2>&1 &
    ui=$!
    tail -n +1 -F "$status_file" 2>/dev/null > "$fifo" 7>&- 8>&- &
    feeder=$!
  fi
  recovery_bin=$(helper_bin openpilot-ssikssik-recovery)
  if [[ -z $recovery_bin ]]; then
    recovery_bin=$(helper_bin openpilot-carrot-recovery)
  fi
  if [[ -z $recovery && -n $recovery_bin ]]; then
    LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
      "$recovery_bin" --port 6999 7>&- 8>&- >> "$log" 2>&1 &
    recovery=$!
  fi
}

status() {
  local line="[$(($(uptime_s) - started))s] $1"
  echo "$line" >> "$log"
  if [[ $boot_mode == 0 ]]; then
    echo "$line"
  fi
  [[ -n $ui ]] && echo "$1" >> "$status_file"
}

fail() {
  status "FAILED: $1"
  [[ -n $feeder ]] && kill "$feeder" 2>/dev/null || true
  [[ -n $ui ]] && kill "$ui" 2>/dev/null || true
  ui=
  feeder=
  if [[ $boot_mode == 1 ]]; then
    local tw_bin
    tw_bin=$(helper_bin openpilot-text-window)
    if [[ -n $tw_bin ]]; then
      LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        "$tw_bin" --source-root "$root" \
        --text "openpilot on-device build failed

$1

Log: $log
Recovery: port 6999

$(tail -n 30 "$log")" || true
    fi
  else
    echo "Build failed: $1 (see $log)" >&2
    tail -n 30 "$log" >&2
  fi
  exit 1
}

free_mb() { df -Pm "$store" | awk 'NR == 2 {print $4}'; }
min_free_mb=1024
if [[ ! -d "$store/target/aarch64-unknown-linux-gnu/release" ]]; then
  min_free_mb=3072
fi
avail_mb=$(free_mb)
if (( avail_mb < min_free_mb )); then
  fail "Insufficient free space in $store: ${avail_mb} MiB available (need >= ${min_free_mb} MiB)"
fi

PANDA_FIRMWARE_FILES=(
  bootstub.panda.bin
  bootstub.panda_h7.bin
  panda.bin.signed
  panda_h7.bin.signed
  panda_tesla_wake.bin.signed
  panda_h7_tesla_wake.bin.signed
)

ensure_panda_firmware() {
  local fw dst src
  mkdir -p "$root/panda/board/obj" || fail "Could not create panda/board/obj"
  for fw in "${PANDA_FIRMWARE_FILES[@]}"; do
    dst="$root/panda/board/obj/$fw"
    if [[ -f $dst && ! -L $dst && -s $dst ]]; then
      continue
    fi
    src="$root/rust/.runtime-active/panda/board/obj/$fw"
    if [[ -f $src && ! -L $src && -s $src ]]; then
      rm -f "$dst"
      cp -l "$src" "$dst" 2>/dev/null || cp "$src" "$dst" || fail "Could not copy Panda firmware $fw"
      chmod 644 "$dst" 2>/dev/null || true
    fi
    if [[ ! -f $dst || -L $dst || ! -s $dst ]]; then
      fail "Missing Panda firmware artifact: panda/board/obj/$fw (install verified CI runtime release)"
    fi
  done
}

start_ui

if [[ $stale_onroad_ignored == 1 ]]; then
  status "Ignoring stale IsOnroad=1 during boot build (openpilot-manager not running)"
fi

if [[ $setup_only == 0 ]]; then
  ensure_panda_firmware
fi

# Unlock comma four CPU/GPU clocks with boot fan and 80C/70C thermal guard during offroad compiles.
start_boot_clocks

# Advance RTC clock past commit/index/Cargo.lock timestamps so Cargo never re-compiles unchanged units.
clock_floor() {
  [[ -f /AGNOS ]] || return 0
  local floor stamp_t file now
  floor=$(git show -s --format=%ct HEAD 2>/dev/null) || return 0
  for file in "$(git rev-parse --git-path index)" rust/Cargo.lock; do
    [[ -e $file ]] || continue
    stamp_t=$(stat -c %Y "$file") || continue
    (( stamp_t > floor )) && floor=$stamp_t
  done
  now=$(date +%s)
  (( now < floor )) || return 0
  status "Advancing clock past checkout timestamp"
  sudo -n date -u -s "@$((floor + 1))" >/dev/null 2>&1 || status "Could not advance clock"
}
clock_floor

# shellcheck source=ssikssik_toolchain.sh
source "$root/rust/tools/ssikssik_toolchain.sh"

sdk="$store/sdk"
sdk_base="https://raw.githubusercontent.com/ajouatom/openpilot/dc2179ef31dc07d33ea692b7002702c76799b4b5/device-inputs"
if [[ ! -x "$sdk/rust/bin/cargo" ]]; then
  [[ ! -e $sdk ]] || fail "Incomplete SDK directory at $sdk (remove it to retry)"
  status "Downloading and verifying Rust ARM64 SDK (~450 MB)"
  tmp_sdk=$(mktemp -d "$store/.sdk.XXXXXXXX")
  for part in sdk.tar.zst.000 sdk.tar.zst.001; do
    if [[ -f "$root/device-inputs/$part" ]]; then
      cp "$root/device-inputs/$part" "$tmp_sdk/" || { rm -rf -- "$tmp_sdk"; fail "Copy failed: $part"; }
    else
      ssikssik_fetch 600 "$sdk_base/$part" "$tmp_sdk/$part" >> "$log" 2>&1 || { rm -rf -- "$tmp_sdk"; fail "Failed to download $part"; }
    fi
  done
  if ! (cd "$tmp_sdk" && sha256sum -c - >> "$log" 2>&1 <<'SUM'
f6429c71cceef68e90a35316e5a82e4e08d15a927e7d8ea630fd4acd3c6c0149  sdk.tar.zst.000
675d3568d15749ad4d90a8df2e20eb9957f4c65be34eb9f1b871c781f81976a3  sdk.tar.zst.001
SUM
  ); then
    rm -rf -- "$tmp_sdk"
    fail "SDK SHA-256 verification failed"
  fi
  status "Unpacking Rust ARM64 SDK"
  mkdir "$tmp_sdk/sdk"
  if ! (cat "$tmp_sdk"/sdk.tar.zst.* | ssikssik_unpack_sdk | tar --no-same-owner -x -C "$tmp_sdk/sdk") >> "$log" 2>&1; then
    rm -rf -- "$tmp_sdk"
    fail "SDK unpack failed"
  fi
  mv -T "$tmp_sdk/sdk" "$sdk" || { rm -rf -- "$tmp_sdk"; fail "Could not finalize SDK"; }
  rm -rf -- "$tmp_sdk"
fi

export OPENPILOT_BUILD_STORE="$store"
export CARGO_HOME="$store/cargo-home"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$store/target}"
export PATH="$sdk/rust/bin:$sdk/capnp/usr/bin:$PATH"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_RELEASE_LTO=false
export CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export CARGO_PROFILE_RELEASE_DEBUG=0
export CC=/usr/bin/gcc
export CXX="$root/rust/tools/device_cxx.sh"
export AR=/usr/bin/ar
export RANLIB=/usr/bin/ranlib
export CXXFLAGS='--param ggc-min-expand=20 --param ggc-min-heapsize=32768'
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=/usr/bin/aarch64-linux-gnu-gcc-13
export LIBCLANG_PATH=/usr/lib/llvm-18/lib
export OPENPILOT_CAPNP="$sdk/capnp/usr/bin/capnp"

status "Preparing private GCC-13 / LLVM-18 toolchain"
ssikssik_compiler device >> "$log" 2>&1 || fail "Could not prepare GCC-13/LLVM-18 toolchain"
export HOST_CC="$CC" HOST_CXX="$CXX" HOST_AR="$AR" HOST_RANLIB="$RANLIB"

export FFMPEG_DIR="$sdk/ffmpeg"
export STARTUP_UI_RAYLIB_ROOT="$sdk/raylib"
export OPENPILOT_ORT_ROOT="$sdk/ort"
export ENCODER_LIBYUV_LIB="$sdk/libyuv/lib"
export LOCATIOND_EIGEN_INCLUDE="$sdk/eigen"
export PARAMSD_EIGEN_INCLUDE="$sdk/eigen"
export OPENPILOT_OPENCV_ROOT="$sdk/opencv"
export OPENPILOT_WEBCAM_OPENCV_ROOT="$sdk/opencv"

export RUSTFLAGS=""
link_dirs=(
  "$sdk/capnp/usr/lib/aarch64-linux-gnu"
  "$sdk/ffmpeg/lib"
  "$sdk/opencv/install/lib"
)
for dir in "${link_dirs[@]}"; do
  export LD_LIBRARY_PATH="$dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  RUSTFLAGS+=" -C link-arg=-Wl,-rpath-link,$dir"
done

ssikssik_stage_x264 "$sdk" "$root" "$store" 1 >> "$log" 2>&1 || fail "Missing verified libx264.so.164"
if [[ -n ${SSIKSSIK_X264_STAGE_DIR:-} ]]; then
  x264_stage=$SSIKSSIK_X264_STAGE_DIR
  export LD_LIBRARY_PATH="$x264_stage${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  RUSTFLAGS+=" -C link-arg=-Wl,-rpath-link,$x264_stage"
fi

if [[ $setup_only == 1 ]]; then
  status "On-device build toolchain ready at $store (cargo=$(command -v cargo), cc=$CC, libclang=$LIBCLANG_PATH)"
  exit 0
fi

# Pin extra rustc compiles onto isolated CPUs 6-7 when >=3 compiles are active.
pinned=
if [[ -f /AGNOS ]]; then
  pinned=$(python3 -I -c '
cores = []
try:
  text = open("/sys/devices/system/cpu/isolated").read().strip()
  isolated = {c for part in text.split(",") if part
              for c in range(int(part.split("-")[0]), int(part.split("-")[-1]) + 1)}
  for core in (6, 7):
    if core in isolated and open(f"/sys/devices/system/cpu/cpu{core}/online").read().strip() == "1":
      cores.append(str(core))
except (OSError, ValueError):
  pass
print(" ".join(cores))
')
fi
if [[ -n $pinned ]]; then
  export DEVICE_BUILD_PINNED_CORES=$pinned
  export RUSTC_WRAPPER="$root/rust/tools/device_rustc.sh"
  status "Using isolated CPUs $pinned for compiles"
fi

# Remove zero-byte artifacts from any prior power-cut build so Cargo rebuilds them cleanly.
deps="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/deps"
if [[ -d $deps ]]; then
  while IFS= read -r -d '' broken; do
    unit=$(basename "$broken"); unit=${unit#lib}; unit=${unit%.*}
    hash=${unit##*-}
    [[ -n $hash && $hash != "$unit" ]] || continue
    rm -f "$deps"/*-"$hash".* "$deps"/*-"$hash"
    rm -rf "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/.fingerprint"/*-"$hash"
    status "Removed broken zero-byte artifact: ${unit%-*}"
  done < <(find "$deps" -maxdepth 1 -type f -size 0 ! -name '*.d' -print0)
fi

# Extract build args from rust/ci/runtime/build-args.json preserving full feature unification.
mapfile -t arguments < <(python3 -I - "$root/rust/ci/runtime/build-args.json" "${selected_bins[@]}" <<'PY'
import json, sys
args = json.load(open(sys.argv[1], encoding="utf-8"))
selected = sys.argv[2:]
valid_bins = set()
i = 0
while i < len(args):
  if args[i] == "--bin" and i + 1 < len(args):
    valid_bins.add(args[i + 1])
    i += 2
  else:
    i += 1
if selected:
  unknown = [b for b in selected if b not in valid_bins]
  if unknown:
    raise SystemExit(f"unknown --bin target(s): {', '.join(unknown)}")
out = []
i = args.index("-p")
while i < len(args):
  if args[i] == "--bin" and i + 1 < len(args):
    if not selected:
      out.extend(["--bin", args[i + 1]])
    i += 2
  elif args[i] in ("-p", "--features") and i + 1 < len(args):
    out.extend([args[i], args[i + 1]])
    i += 2
  else:
    out.append(args[i])
    i += 1
for b in selected:
  out.extend(["--bin", b])
print("\n".join(out))
PY
) || fail "Could not parse rust/ci/runtime/build-args.json"

binaries=()
for ((i = 0; i < ${#arguments[@]}; i++)); do
  [[ ${arguments[i]} == --bin ]] && binaries+=("${arguments[i + 1]}")
done
[[ ${#binaries[@]} -gt 0 ]] || fail "No binaries selected to build"

compile_with_jobs() {
  local jobs=$1 done_count=0 line
  status "Compiling ${#binaries[@]} binary target(s) with -j $jobs"
  while IFS= read -r line; do
    echo "$line" >> "$log"
    case $line in
      *Compiling*)
        done_count=$((done_count + 1))
        [[ -n $ui ]] && echo "Compiling ${line##*Compiling } · $done_count" >> "$status_file"
        if [[ $boot_mode == 0 && $((done_count % 25)) == 0 ]]; then
          echo "[$(($(uptime_s) - started))s] Compiled $done_count units..."
        fi
        ;;
    esac
  done < <(
    echo 1000 > /proc/self/oom_score_adj 2>/dev/null || true
    exec taskset -c 0-7 cargo \
      --config 'source.crates-io.replace-with="device-vendor"' \
      --config "source.device-vendor.directory=\"$sdk/vendor\"" \
      build --manifest-path rust/Cargo.toml --locked --offline --release \
      --message-format=json-render-diagnostics \
      --target aarch64-unknown-linux-gnu \
      -j "$jobs" "${arguments[@]}" 2>&1 > "$store/artifacts.jsonl"
  )
  wait $!
  local rc=$?
  compiled=$((compiled + done_count))
  return $rc
}

job_ladder=(4 3 2 1)
if [[ -n $custom_jobs ]]; then
  job_ladder=("$custom_jobs")
elif [[ -n ${CARGO_BUILD_JOBS:-} ]]; then
  job_ladder=("$CARGO_BUILD_JOBS")
fi

built=0
compiled=0
for jobs in "${job_ladder[@]}"; do
  if compile_with_jobs "$jobs"; then
    built=1
    break
  fi
  status "Compile stopped at -j $jobs (retrying with fewer jobs)"
done
[[ $built == 1 ]] || fail "Cargo compilation failed"

status "Installing ${#binaries[@]} binary target(s) into rust/bin"
output="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release"

# Materialize rust/bin as a real directory if it currently symlinks into .runtime-active,
# hardlinking all companion assets (models, libs, ffmpeg, DBCs, fonts, licenses) at zero disk cost.
if [[ -L "$root/rust/bin" ]]; then
  src_bin=$(CDPATH= cd -- "$root/rust/bin" && pwd -P) || fail "Could not resolve rust/bin symlink"
  staging_bin="$root/rust/.bin-device-new"
  rm -rf -- "$staging_bin"
  cp -al "$src_bin" "$staging_bin" || fail "Could not hardlink companions into rust/.bin-device-new"
  for binary in "${binaries[@]}"; do
    [[ -x "$output/$binary" ]] || fail "Built binary missing: $output/$binary"
    rm -f "$staging_bin/$binary"
    install -m 755 "$output/$binary" "$staging_bin/.$binary.tmp" &&
      mv -f "$staging_bin/.$binary.tmp" "$staging_bin/$binary" ||
      fail "Could not install $binary"
  done
  if [[ -d "$staging_bin/radarcan-dbc" && -d "$root/opendbc_repo/opendbc/dbc" ]]; then
    for dbc in "$root"/opendbc_repo/opendbc/dbc/*.dbc; do
      [[ -f $dbc ]] || continue
      name=${dbc##*/}
      rm -f "$staging_bin/radarcan-dbc/$name"
      cp "$dbc" "$staging_bin/radarcan-dbc/.$name.tmp" &&
        mv -f "$staging_bin/radarcan-dbc/.$name.tmp" "$staging_bin/radarcan-dbc/$name" ||
        fail "Could not install DBC $name"
    done
  fi
  ensure_panda_firmware
  if [[ ${#selected_bins[@]} == 0 && -x "$staging_bin/openpilot-manager" ]]; then
    status "Verifying installed native services and artifacts"
    if ! LD_LIBRARY_PATH="$staging_bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
         "$staging_bin/openpilot-manager" --check-services --root "$root" --bin-dir "$staging_bin" >> "$log" 2>&1; then
      rm -rf -- "$staging_bin"
      fail "Native service verification failed after build (see $log)"
    fi
  fi
  rm -f "$root/rust/bin" && mv -T "$staging_bin" "$root/rust/bin" ||
    fail "Could not activate materialized rust/bin"
else
  mkdir -p "$root/rust/bin"
  for binary in "${binaries[@]}"; do
    [[ -x "$output/$binary" ]] || fail "Built binary missing: $output/$binary"
    install -m 755 "$output/$binary" "$root/rust/bin/.$binary.tmp" &&
      mv -f "$root/rust/bin/.$binary.tmp" "$root/rust/bin/$binary" ||
      fail "Could not install $binary"
  done
  if [[ -d "$root/rust/bin/radarcan-dbc" && -d "$root/opendbc_repo/opendbc/dbc" ]]; then
    for dbc in "$root"/opendbc_repo/opendbc/dbc/*.dbc; do
      [[ -f $dbc ]] || continue
      name=${dbc##*/}
      cp "$dbc" "$root/rust/bin/radarcan-dbc/.$name.tmp" &&
        mv -f "$root/rust/bin/radarcan-dbc/.$name.tmp" "$root/rust/bin/radarcan-dbc/$name" ||
        fail "Could not install DBC $name"
    done
  fi
  ensure_panda_firmware
  if [[ ${#selected_bins[@]} == 0 && -x "$root/rust/bin/openpilot-manager" ]]; then
    status "Verifying installed native services and artifacts"
    if ! LD_LIBRARY_PATH="$root/rust/bin/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
         "$root/rust/bin/openpilot-manager" --check-services --root "$root" >> "$log" 2>&1; then
      fail "Native service verification failed after build (see $log)"
    fi
  fi
fi

# Switch launcher identity from packaged manifest to device-built HEAD.
rm -f "$root/rust/runtime-manifest.json" "$root/rust/.runtime-active"
if [[ ${#selected_bins[@]} == 0 ]]; then
  rm -f "$pending_stamp"
  echo "$head" > "$stamp"
elif [[ ! -f $pending_stamp ]]; then
  echo "$head" > "$stamp"
fi
if [[ $boot_mode == 1 ]]; then
  rm -rf "$root/rust/.runtime-packages" "$root/rust/.runtime-bootstrap" \
    "$root/rust/.runtime-install-rollback" "$root/rust/.runtime-install-journal.json"
fi

status "Build complete in $(($(uptime_s) - started))s: $compiled crates compiled for ${head:0:10}"

# Sweep stale Cargo target artifacts after a full build (never after a --bin subset build).
if [[ ${#selected_bins[@]} == 0 && -f "$store/artifacts.jsonl" && -f "$root/rust/tools/device_sweep_target.py" ]]; then
  python3 -I "$root/rust/tools/device_sweep_target.py" "$CARGO_TARGET_DIR" "$store/artifacts.jsonl" >> "$log" 2>&1 || true
fi
