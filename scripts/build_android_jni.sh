#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SDK_DIR="${ANDROID_HOME:-/home/woolly/Development/android-sdk}"
NDK_DIR="${ANDROID_NDK_HOME:-$(ls -d "$SDK_DIR/ndk/"* 2>/dev/null | sort -V | tail -n 1)}"

if [[ -z "$NDK_DIR" || ! -d "$NDK_DIR" ]]; then
  echo "Android NDK not found under $SDK_DIR/ndk (set ANDROID_NDK_HOME)" >&2
  exit 1
fi

NDK_BIN="$NDK_DIR/toolchains/llvm/prebuilt/linux-x86_64/bin"
STRIP_BIN="$NDK_BIN/llvm-strip"

export CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$NDK_BIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android26-clang"

export CC_x86_64_linux_android="$NDK_BIN/x86_64-linux-android26-clang"
export AR_x86_64_linux_android="$NDK_BIN/llvm-ar"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$NDK_BIN/x86_64-linux-android26-clang"

cd "$ROOT_DIR"

echo "Building release liboxide_android_core.so for arm64-v8a and x86_64..."
cargo build --release -p oxide-android-core \
  --target aarch64-linux-android \
  --target x86_64-linux-android

mkdir -p \
  android/app/src/main/jniLibs/arm64-v8a \
  android/app/src/main/jniLibs/x86_64

cp target/aarch64-linux-android/release/liboxide_android_core.so \
  android/app/src/main/jniLibs/arm64-v8a/liboxide_android_core.so
cp target/x86_64-linux-android/release/liboxide_android_core.so \
  android/app/src/main/jniLibs/x86_64/liboxide_android_core.so

"$STRIP_BIN" --strip-unneeded \
  android/app/src/main/jniLibs/arm64-v8a/liboxide_android_core.so \
  android/app/src/main/jniLibs/x86_64/liboxide_android_core.so || true

ls -lh \
  android/app/src/main/jniLibs/arm64-v8a/liboxide_android_core.so \
  android/app/src/main/jniLibs/x86_64/liboxide_android_core.so
