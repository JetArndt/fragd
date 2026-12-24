#!/usr/bin/env bash
# Build the Android APK (arm64-v8a, armeabi-v7a, x86_64) on Linux/macOS with the
# Android SDK + NDK and Rust Android targets installed.
#
# Required environment:
#   ANDROID_SDK_ROOT (or ANDROID_HOME), ANDROID_NDK_HOME
# Optional:
#   VERSION (default 0.1.0), ANDROID_ABIS (default "arm64-v8a armeabi-v7a x86_64")
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION="${VERSION:-0.1.0}"
NDK_HOME="${ANDROID_NDK_HOME:-${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}/ndk/27.2.12479018}"
if [ ! -d "$NDK_HOME" ]; then
  echo "Android NDK not found at $NDK_HOME (set ANDROID_NDK_HOME)" >&2
  exit 1
fi
export ANDROID_NDK_HOME="$NDK_HOME"

# 1. Cross-compile the Rust engine + JNI entry points for each ABI.
cargo ndk \
  -t arm64-v8a \
  -t armeabi-v7a \
  -t x86_64 \
  -o "$ROOT/platforms/android/app/src/main/jniLibs" \
  build --release -p fragd-ffi

# 2. Build the WebView host APK (Gradle also syncs ../../web into assets).
cd "$ROOT/platforms/android"
chmod +x ./gradlew
./gradlew --no-daemon assembleRelease

mkdir -p "$ROOT/dist"
cp app/build/outputs/apk/release/app-release.apk "$ROOT/dist/fragd-${VERSION}-android.apk"
echo "Built dist/fragd-${VERSION}-android.apk"
