#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

echo "==> Running unit tests (protocol, bridge, config, spell table)..."
cargo test --workspace

echo "==> Building Linux Steam Controller bridge (er-sc-bridge)..."
cargo build --release -p er-sc-bridge

echo "==> Cross-compiling Windows Elden Ring DLL (er_steamcontroller.dll)..."
cargo xwin build --release --target x86_64-pc-windows-msvc -p er-steamcontroller-mod

echo ""
echo "Build complete:"
echo "  Linux bridge: target/release/er-sc-bridge"
echo "  Windows DLL:  target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll"
