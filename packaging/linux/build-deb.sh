#!/usr/bin/env bash
# Build a Debian package from build/desktop (Linux CMake build directory).
# Usage: packaging/linux/build-deb.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
VERSION="${VERSION:-0.1.0}"
ARCH="${ARCH:-amd64}"
BUILD_DIR="${BUILD_DIR:-build/desktop}"
DIST_DIR="${DIST_DIR:-dist}"
STAGE="build/pkg-deb"

packaging/linux/stage-usr.sh "$ROOT/$BUILD_DIR" "$ROOT/$STAGE"
mkdir -p "$STAGE/DEBIAN"
INSTALLED_SIZE="$(du -sk "$STAGE/usr" | cut -f1)"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: fragd
Version: ${VERSION}
Section: net
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libc6 (>= 2.35), libgcc-s1, libgtk-3-0 | libgtk-3-0t64, libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37
Maintainer: Zeax <fragd@localhost>
Homepage: https://fragd.org
Description: Local-network file sharing between devices
 FRAGD sends files directly between PCs and phones on the same local network.
 Devices are identified by a six-character code, every transfer needs explicit
 approval, and data is end-to-end encrypted with Noise XX.
EOF

mkdir -p "$DIST_DIR"
dpkg-deb --build --root-owner-group "$STAGE" "$DIST_DIR/fragd_${VERSION}_${ARCH}.deb"
echo "Built $DIST_DIR/fragd_${VERSION}_${ARCH}.deb"
