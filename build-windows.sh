#!/bin/sh
# Cross-builds for 64-bit Windows on macOS, with the Windows SDK that cargo-xwin cached.
#   ./build-windows.sh [cargo command and arguments, instead of: build --release]
set -eu
cd "$(dirname "$0")"
sdk="${XWIN_DIR:-$HOME/Library/Caches/cargo-xwin/xwin}"
[ -d "$sdk/crt/lib/x86_64" ] || { echo "No Windows SDK in $sdk (set XWIN_DIR)" >&2; exit 1; }
export LIB="$sdk/crt/lib/x86_64;$sdk/sdk/lib/um/x86_64;$sdk/sdk/lib/ucrt/x86_64"
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static -C link-arg=/IGNORE:4099 ${REMAP:-}"
# llvm-rc, for the icon
export PATH="$PATH:/opt/homebrew/opt/llvm/bin"
# libraries in C
export CC_x86_64_pc_windows_msvc=clang-cl AR_x86_64_pc_windows_msvc=llvm-lib
export CFLAGS_x86_64_pc_windows_msvc="${C_REMAP:+/clang:$C_REMAP} /imsvc$sdk/crt/include /imsvc$sdk/sdk/include/ucrt /imsvc$sdk/sdk/include/um /imsvc$sdk/sdk/include/shared"
export CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc="$PWD/tools/windows.cmake"
# GPUI's shaders, from tools/compile-shaders.ps1: only Windows can compile them
export GPUI_SHADERS_DIR="$PWD/target/win/shaders"
[ $# -gt 0 ] || set -- build --release
command=$1
shift
cargo "$command" --target x86_64-pc-windows-msvc --target-dir "${CARGO_TARGET_DIR:-target/win}" "$@"
