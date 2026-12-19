#!/usr/bin/env bash
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
worker_dir="$repo_root/crates/oc-codemode/bun-worker"
default_cache="$repo_root/target"
# Match run.sh: only use the external cache when WD-SN770 is actually mounted,
# not when a stale mountpoint directory merely exists on the internal disk.
if mount | awk -v target="/Volumes/WD-SN770" '$2 == "on" && $3 == target { found = 1 } END { exit !found }'; then
  default_cache="/Volumes/WD-SN770/codex-cache/opencode-rust"
fi
cache="${OPENCODE_RUST_CACHE_DIR:-$default_cache}"
output="${1:-$cache/build-target/opencode-rs-codemode-bun-worker}"

os="$(uname -s)"
arch="$(uname -m)"
case "$os/$arch" in
  Darwin/arm64)  bun_target="bun-darwin-arm64" ;;
  Darwin/x86_64) bun_target="bun-darwin-x64" ;;
  Linux/x86_64)  bun_target="bun-linux-x64" ;;
  Linux/aarch64|Linux/arm64) bun_target="bun-linux-arm64" ;;
  *)
    echo "Unsupported platform for Bun Code Mode worker: $os/$arch" >&2
    exit 1
    ;;
esac

if ! command -v bun >/dev/null 2>&1; then
  echo "Bun 1.4.4 or 1.4.5 is required to build the Code Mode worker." >&2
  exit 1
fi
version="$(bun --version)"
if [[ "$version" != "1.4.4" && "$version" != "1.4.5" ]]; then
  echo "Expected validated Bun 1.4.4 or 1.4.5, found $version." >&2
  exit 1
fi

mkdir -p "$(dirname "$output")"
cd "$worker_dir"
bun install --frozen-lockfile
bun build worker.ts --compile --target="$bun_target" --outfile "$output"
smoke='{"code":"return 42;","timeout_ms":1000,"bindings":[],"custom_globals":[],"extensions":[],"tools":[],"max_tool_calls":null,"max_output_bytes":null}'
result="$(printf '%s\n' "$smoke" | "$output")"
if [[ "$result" != *'"value":42'* ]]; then
  echo "Packaged Bun Code Mode worker smoke test failed: $result" >&2
  exit 1
fi
echo "Built $output ($bun_target) with Bun $version and the frozen worker lockfile."
