#!/usr/bin/env bash
# Build a /usr-like staging tree for .deb and AppImage from a Linux desktop build.
# Usage: stage-usr.sh <build-dir-with-fragd-lib-web> <stage-root>
set -euo pipefail

BUILD_DIR="$(cd "$1" && pwd)"
STAGE="$2"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"

for required in fragd libfragd_core.so web/index.html; do
  if [ ! -e "$BUILD_DIR/$required" ]; then
    echo "stage-usr: missing $BUILD_DIR/$required" >&2
    exit 1
  fi
done

rm -rf "$STAGE"
mkdir -p "$STAGE/usr/lib/fragd" "$STAGE/usr/bin" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/icons/hicolor/256x256/apps" \
  "$STAGE/usr/share/icons/hicolor/128x128/apps"

cp "$BUILD_DIR/fragd" "$STAGE/usr/lib/fragd/fragd"
cp "$BUILD_DIR/libfragd_core.so" "$STAGE/usr/lib/fragd/libfragd_core.so"
cp -R "$BUILD_DIR/web" "$STAGE/usr/lib/fragd/web"
chmod 755 "$STAGE/usr/lib/fragd/fragd"
ln -s ../lib/fragd/fragd "$STAGE/usr/bin/fragd"

cp "$ROOT/packaging/linux/org.fragd.FRAGD.desktop" "$STAGE/usr/share/applications/org.fragd.FRAGD.desktop"
cp "$ROOT/packaging/icons/org.fragd.FRAGD-256.png" "$STAGE/usr/share/icons/hicolor/256x256/apps/org.fragd.FRAGD.png"
cp "$ROOT/packaging/icons/org.fragd.FRAGD-128.png" "$STAGE/usr/share/icons/hicolor/128x128/apps/org.fragd.FRAGD.png"
