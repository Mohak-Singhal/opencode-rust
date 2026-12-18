#!/usr/bin/env bash
# Validate a release candidate without publishing or installing anything.
set -euo pipefail
if [ "$#" -ne 2 ]; then
  echo 'usage: verify-release-candidate.sh <archive.tar.gz> <expected-platform>' >&2
  exit 2
fi
archive="$1"
platform="$2"
case "$platform" in linux-x64|darwin-arm64) ;; *) echo 'unsupported candidate platform' >&2; exit 2;; esac
[ -f "$archive" ] || { echo 'archive missing' >&2; exit 1; }
root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT
# Reject absolute paths, parent traversal, symlinks, hardlinks and special entries.
python3 - "$archive" <<'PY'
import sys,tarfile,pathlib
with tarfile.open(sys.argv[1], 'r:gz') as tar:
    members=tar.getmembers()
    if len(members)>20 or not members:
        raise SystemExit('unexpected archive entry count')
    roots=set()
    for item in members:
        p=pathlib.PurePosixPath(item.name)
        if (not item.name or p.is_absolute() or '..' in p.parts
            or not (item.isdir() or item.isfile())
            or item.issym() or item.islnk()):
            raise SystemExit('unsafe archive entry: '+item.name)
        roots.add(p.parts[0])
    if len(roots)!=1:
        raise SystemExit('archive must contain exactly one top-level directory')
PY
tar -xzf "$archive" -C "$root"
base="$(find "$root" -mindepth 1 -maxdepth 1 -type d | head -1)"
[ -n "$base" ] || { echo 'archive root missing' >&2; exit 1; }
case "$(basename "$base")" in opencode-rs-v*"-$platform") ;; *) echo 'archive name/platform mismatch' >&2; exit 1;; esac
for file in opencode-rs opencode-rs-codemode-bun-worker opencode-rs-bun-fetch-worker; do
  [ -f "$base/$file" ] && [ -x "$base/$file" ] || { echo "missing executable: $file" >&2; exit 1; }
done
for file in LICENSE LICENSE-opencode; do
  [ -s "$base/$file" ] || { echo "missing license: $file" >&2; exit 1; }
done
"$base/opencode-rs" --version
"$base/opencode-rs" --help >/dev/null
echo "Release candidate archive verified: $archive"
