#!/usr/bin/env bash
# Build FRAGD on Linux or macOS: desktop app, relay server and headless client.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> Building desktop app"
cmake -S apps/desktop -B build/desktop -DCMAKE_BUILD_TYPE=Release
cmake --build build/desktop --parallel

echo "==> Building relay server and headless client"
cargo build --release -p fragd-server -p fragd-cli

echo
echo "Build complete."
echo "  Desktop app : build/desktop/fragd (build/desktop/FRAGD.app on macOS)"
echo "  Relay       : target/release/fragd-server"
echo "  Headless CLI: target/release/fragd"
