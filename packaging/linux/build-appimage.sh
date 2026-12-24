#!/usr/bin/env bash
# Build a portable x86_64 AppImage from build/desktop (Linux CMake build directory).
# The AppImage uses the system GTK 3 / WebKitGTK 4.1 libraries (as most desktop
# WebView applications do); it is not a bundled browser runtime.
# Usage: packaging/linux/build-appimage.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
VERSION="${VERSION:-0.1.0}"
BUILD_DIR="${BUILD_DIR:-build/desktop}"
DIST_DIR="${DIST_DIR:-dist}"
APPDIR="$ROOT/build/AppDir"
TOOL_DIR="$ROOT/build/appimagetool"

rm -rf "$APPDIR"
mkdir -p "$APPDIR"
packaging/linux/stage-usr.sh "$ROOT/$BUILD_DIR" "$APPDIR"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/lib/fragd/fragd" "$@"
EOF
chmod 755 "$APPDIR/AppRun"

cp packaging/linux/org.fragd.FRAGD.desktop "$APPDIR/org.fragd.FRAGD.desktop"
cp packaging/icons/org.fragd.FRAGD-256.png "$APPDIR/org.fragd.FRAGD.png"
chmod 755 "$APPDIR/usr/lib/fragd/fragd"

APPIMAGETOOL="${APPIMAGETOOL:-}"
if [ -z "$APPIMAGETOOL" ]; then
  mkdir -p "$TOOL_DIR"
  APPIMAGETOOL="$TOOL_DIR/appimagetool-x86_64.AppImage"
  if [ ! -f "$APPIMAGETOOL" ]; then
    curl -fsSL -o "$APPIMAGETOOL" \
      "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
    chmod +x "$APPIMAGETOOL"
  fi
fi

mkdir -p "$DIST_DIR"
ARCH=x86_64 "$APPIMAGETOOL" --appimage-extract-and-run "$APPDIR" \
  "$ROOT/$DIST_DIR/fragd-${VERSION}-linux-x86_64.AppImage"
echo "Built $DIST_DIR/fragd-${VERSION}-linux-x86_64.AppImage"
