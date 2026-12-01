#!/usr/bin/env bash
set -euo pipefail

# Runs er-sc-bridge alongside me3 and cleans up the bridge when the game exits.
# Override ME3_PROFILE or pass extra args as needed.
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
bridge_bin="$repo_root/target/release/er-sc-bridge"

if [ ! -x "$bridge_bin" ]; then
    echo "Bridge binary not found at $bridge_bin — run scripts/build.sh first." >&2
    exit 1
fi

"$bridge_bin" &
bridge_pid=$!
trap 'kill "$bridge_pid" 2>/dev/null || true; wait "$bridge_pid" 2>/dev/null || true' EXIT INT TERM

me3 launch -g eldenring -p "${ME3_PROFILE:-eldenring-default}" "$@"
