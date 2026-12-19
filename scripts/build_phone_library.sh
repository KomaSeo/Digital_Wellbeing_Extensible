#!/usr/bin/env bash
# Build the phone library (apps/phone, the phone's own agent) for the Android app: it goes to
# android/app/src/main/jniLibs/<abi>/libdigital_wellbeing_phone.so, where Gradle packs it.
#
# Needs the Android NDK (ANDROID_NDK_HOME, or ANDROID_NDK_LATEST_HOME on GitHub's runners) and
# Rust. Phones are 64-bit ARM; pass more ABIs to build them too, e.g. `x86_64` for an emulator.
set -euo pipefail
cd "$(dirname "$0")/.."
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-${ANDROID_NDK_LATEST_HOME:-}}"
if [ -z "$ANDROID_NDK_HOME" ]; then
  echo "set ANDROID_NDK_HOME to the Android NDK" >&2
  exit 1
fi
abis=("arm64-v8a" "$@")
targets=()
for abi in "${abis[@]}"; do
  case "$abi" in
    arm64-v8a) rustup target add aarch64-linux-android ;;
    x86_64) rustup target add x86_64-linux-android ;;
    *) echo "unknown ABI $abi" >&2; exit 1 ;;
  esac
  targets+=(-t "$abi")
done
command -v cargo-ndk >/dev/null || cargo install cargo-ndk --locked
# Without the debugging symbols the library is about a third of its size.
CARGO_PROFILE_RELEASE_STRIP=symbols cargo ndk "${targets[@]}" -o android/app/src/main/jniLibs \
  build --release -p digital_wellbeing_phone
ls -l android/app/src/main/jniLibs/*/libdigital_wellbeing_phone.so
