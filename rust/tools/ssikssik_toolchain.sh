# Private Ubuntu arm64 tools on AGNOS. Never write to the system toolchain.
ssikssik_unpack_sdk() {
  if command -v zstd >/dev/null; then
    zstd -dc
  else
    "${SSIKSSIK_BUILD_PYTHON:-python3}" -c 'import sys, zstandard; zstandard.ZstdDecompressor().copy_stream(sys.stdin.buffer, sys.stdout.buffer)'
  fi
}

ssikssik_compiler() {
  local mode=$1 manifest=rust/ci/runtime/ssikssik-gcc.sha256
  local part file hash directory cache key
  if [[ ! -x /usr/bin/aarch64-linux-gnu-gcc-13 || ! -x /usr/bin/g++ || ${SSIKSSIK_PRIVATE_GCC:-0} == 1 ]]; then
    key=$(sha256sum "$manifest" | cut -d' ' -f1)
    cache="$store/gcc-$key"
    for part in gcc llvm; do
      if [[ $part == llvm && $mode != offline ]]; then continue; fi
      directory="$cache/$part"
      if [[ ! -d $directory ]]; then
        mkdir -p "$cache"
        (
          tmp=$(mktemp -d "$cache/.unpack.XXXXXXXX")
          trap 'rm -rf -- "$tmp"' EXIT
          while read -r hash file; do
            if [[ $file == pool/main/l/llvm-toolchain-* ]]; then
              [[ $part == llvm ]] || continue
            else
              [[ $part == gcc ]] || continue
            fi
            if [[ -f "$store/debs/${file##*/}" ]]; then
              cp "$store/debs/${file##*/}" "$tmp/input.deb"
            else
              curl --proto '=https' --proto-redir '=https' --max-time 300 -fsSL --retry 2 \
                "https://ports.ubuntu.com/ubuntu-ports/$file" -o "$tmp/input.deb"
            fi
            echo "$hash  $tmp/input.deb" | sha256sum -c -
            dpkg-deb -x "$tmp/input.deb" "$tmp/tools"
          done < "$manifest"
          mv -T "$tmp/tools" "$directory"
        )
      fi
      export LD_LIBRARY_PATH="$directory/usr/lib/aarch64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    done
    export PATH="$cache/gcc/usr/bin:$PATH"
    # The AGNOS 20.8 image already supplies libgcc, startup objects and C++ headers.
    export LIBRARY_PATH="/usr/lib/gcc/aarch64-linux-gnu/13${LIBRARY_PATH:+:$LIBRARY_PATH}"
    export C_INCLUDE_PATH="/usr/lib/gcc/aarch64-linux-gnu/13/include${C_INCLUDE_PATH:+:$C_INCLUDE_PATH}"
    export CPLUS_INCLUDE_PATH="/usr/include/c++/13:/usr/include/aarch64-linux-gnu/c++/13:/usr/include/c++/13/backward:$C_INCLUDE_PATH"
    export CC="$cache/gcc/usr/bin/aarch64-linux-gnu-gcc-13"
    export OPENPILOT_DEVICE_CXX="$cache/gcc/usr/bin/aarch64-linux-gnu-g++-13"
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$CC"
    if [[ $mode == offline ]]; then export LIBCLANG_PATH="$cache/llvm/usr/lib/llvm-18/lib"; fi
  fi
}
