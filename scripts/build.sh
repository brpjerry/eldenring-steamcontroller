#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

echo "==> Running unit tests (core HID parser, layouts, state machine, config, spell table)..."
cargo test --workspace

echo "==> Cross-compiling Windows Elden Ring DLL (er_steamcontroller.dll)..."
cargo xwin build --release --target x86_64-pc-windows-msvc -p er-steamcontroller-mod

echo ""
echo "Build complete:"
echo "  Windows DLL: target/x86_64-pc-windows-msvc/release/er_steamcontroller.dll"
