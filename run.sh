#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$root"
default_cache="$root/target"
[[ -d "/Volumes/WD-SN770" ]] && default_cache="/Volumes/WD-SN770/codex-cache/opencode-rust"
cache="${OPENCODE_RUST_CACHE_DIR:-$default_cache}"
export CARGO_TARGET_DIR="$cache/build-target"
export TMPDIR="${TMPDIR:-$cache/tmp}"
export CARGO_INCREMENTAL=0
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR"
worker="$CARGO_TARGET_DIR/release/opencode-rs-codemode-bun-worker"
"$root/scripts/build-codemode-bun-worker.sh" "$worker"
"$root/scripts/build-bun-fetch-worker.sh" "$CARGO_TARGET_DIR/release/opencode-rs-bun-fetch-worker"
cargo run --release --locked -p opencode-rs --features opencode-rs/bun-prototype --config "env.TMPDIR.value=\"$TMPDIR\"" -- "$@"
