#!/usr/bin/env bash
# Build on AArch64 Linux. This script never installs an OS, flashes a board,
# changes CPU settings or starts a service. No weights or Panda bundles needed.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
mode=${1:-services}
case "$mode" in
  services|all|replay|test) ;;
  *) echo "usage: $0 [services|all|replay|test]" >&2; exit 2 ;;
esac
[[ $(uname -sm) == "Linux aarch64" ]] || { echo "AArch64 Linux required" >&2; exit 1; }
store=${OPENPILOT_BUILD_STORE:-"$HOME/.cache/ssikssik-rust"}
mkdir -p "$store"
store=$(cd "$store" && pwd -P)
sdk=$store/sdk
if [[ ! -x $sdk/rust/bin/cargo ]]; then
  # Only fetch the two pinned compiler/vendor chunks. Do not replace a
  # different toolchain, extract a camera model or overwrite vehicle files.
  [[ ! -e $sdk ]] || { echo "Incomplete SDK at $sdk" >&2; exit 1; }
  tmp=$(mktemp -d "$store/.sdk.XXXXXXXX")
  trap 'rm -rf -- "$tmp"' EXIT
  base=https://raw.githubusercontent.com/ajouatom/openpilot/dc2179ef31dc07d33ea692b7002702c76799b4b5/device-inputs
  for part in sdk.tar.zst.000 sdk.tar.zst.001; do
    if [[ -f device-inputs/$part ]]; then
      cp "device-inputs/$part" "$tmp/"
    else
      curl --proto '=https' --proto-redir '=https' -fLsS --retry 2 "$base/$part" -o "$tmp/$part"
    fi
  done
  (cd "$tmp" && sha256sum -c - <<'SUM'
f6429c71cceef68e90a35316e5a82e4e08d15a927e7d8ea630fd4acd3c6c0149  sdk.tar.zst.000
675d3568d15749ad4d90a8df2e20eb9957f4c65be34eb9f1b871c781f81976a3  sdk.tar.zst.001
SUM
  )
  mkdir "$tmp/sdk"
  cat "$tmp"/sdk.tar.zst.* | zstd -dc | tar --no-same-owner -x -C "$tmp/sdk"
  mv -T "$tmp/sdk" "$sdk"
fi
export OPENPILOT_BUILD_STORE="$store" CARGO_HOME="$store/cargo-home"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$store/target"}
export PATH="$sdk/rust/bin:$sdk/capnp/usr/bin:$PATH"
export CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_DEBUG=0
export CC=/usr/bin/gcc CXX="$root/rust/tools/device_cxx.sh" AR=/usr/bin/ar RANLIB=/usr/bin/ranlib
export HOST_CC=$CC HOST_CXX=$CXX HOST_AR=$AR HOST_RANLIB=$RANLIB
export CXXFLAGS='--param ggc-min-expand=20 --param ggc-min-heapsize=32768'
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=/usr/bin/aarch64-linux-gnu-gcc-13
export LIBCLANG_PATH=/usr/lib/llvm-18/lib OPENPILOT_CAPNP="$sdk/capnp/usr/bin/capnp"
export FFMPEG_DIR="$sdk/ffmpeg" STARTUP_UI_RAYLIB_ROOT="$sdk/raylib" OPENPILOT_ORT_ROOT="$sdk/ort"
export ENCODER_LIBYUV_LIB="$sdk/libyuv/lib" LOCATIOND_EIGEN_INCLUDE="$sdk/eigen" PARAMSD_EIGEN_INCLUDE="$sdk/eigen"
export OPENPILOT_OPENCV_ROOT="$sdk/opencv" OPENPILOT_WEBCAM_OPENCV_ROOT="$sdk/opencv"
export RUSTFLAGS=""
for dir in "$sdk/capnp/usr/lib/aarch64-linux-gnu" "$sdk/ffmpeg/lib" "$sdk/opencv/install/lib"; do
  export LD_LIBRARY_PATH="$dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  RUSTFLAGS+=" -C link-arg=-Wl,-rpath-link,$dir"
done
bins=(openpilot-logmessaged openpilot-proclogd-runtime statsd-rs)
command=build
case $mode in
  services)
    args=(-p openpilot-proclogd -p openpilot-logmessaged -p openpilot-statsd)
    for bin in "${bins[@]}"; do args+=(--bin "$bin"); done ;;
  all)
    mapfile -t args < <(python3 -c 'import json; args=json.load(open("rust/ci/runtime/build-args.json")); print(*args[args.index("-p"):],sep="\n")')
    [[ ${args[0]} == -p ]] ;;
  test)
    command=test
    args=(--lib --no-fail-fast)
    for crate in desire runtime-launcher proclogd logmessaged statsd jetlink driving-modeld card \
                 selfdrived controlsd carrot-man carrot-navi plannerd radard managed-entry; do
      args+=(-p "openpilot-$crate")
    done
    args+=(--features openpilot-card/native,openpilot-carrot-man/native-skip-miri,openpilot-carrot-navi/native,openpilot-controlsd/native,openpilot-plannerd/native-skip-miri,openpilot-radard/native-skip-miri
           -- --include-ignored) ;;
  replay) args=(-p openpilot-driving-modeld --example desire_replay) ;;
esac
cargo --config 'source.crates-io.replace-with="device-vendor"' --config "source.device-vendor.directory=\"$sdk/vendor\"" \
  "$command" --manifest-path rust/Cargo.toml --locked --offline --release --target aarch64-unknown-linux-gnu \
  -j "${CARGO_BUILD_JOBS:-4}" "${args[@]}"
if [[ $mode == test ]]; then exit 0; fi
dest="$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release"
if [[ $mode == replay ]]; then
  echo "$dest/examples/desire_replay"
  exit 0
fi
# Only the three diagnostic services may be selected by the C4 manager.
mkdir -p rust/bin
rm -f rust/bin/ssikssik-services.sha256
for bin in "${bins[@]}"; do
  install -m755 "$dest/$bin" "rust/bin/.$bin.new"
  mv "rust/bin/.$bin.new" "rust/bin/$bin"
done
sha256sum "${bins[@]/#/rust\/bin\/}" openpilot/cereal/{log,custom,deprecated}.capnp \
  opendbc_repo/opendbc/car/car.capnp openpilot/cereal/services.py > rust/bin/.services.tmp
mv rust/bin/.services.tmp rust/bin/ssikssik-services.sha256
