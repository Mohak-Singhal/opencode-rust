#!/usr/bin/env bash
# Install a signed OpenCode Rust release into a user-owned directory.
set -euo pipefail
repo="${OPENCODE_RUST_REPOSITORY:-Mohak-Singhal/opencode-rust}"
base="https://github.com/${repo}/releases/download"
api="https://api.github.com/repos/${repo}/releases/latest"
platform=""
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) platform=darwin-arm64 ;;
  Linux:x86_64) platform=linux-x64 ;;
  *) echo 'Unsupported OS/architecture; supported: macOS arm64, Linux x86_64' >&2; exit 1 ;;
esac
for cmd in curl openssl python3 tar; do command -v "$cmd" >/dev/null || { echo "Missing dependency: $cmd" >&2; exit 1; }; done
# Pin the public key in this installer; do not trust a key downloaded with the release.
trusted_key='d2e2d391f5c3a9acb6dbd7505512ce20431d6e86564d1417fc8906bddcd9849c'
[[ "$trusted_key" =~ ^[0-9a-fA-F]{64}$ ]] || { echo 'Installer has no trusted signing key configured' >&2; exit 1; }
work="$(mktemp -d)"
prefix="${OPENCODE_RUST_INSTALL_DIR:-$HOME/.local/share/opencode-rust}"
mkdir -p "$prefix"
# Stage on the same filesystem as the target so the final rename is atomic.
stage="$(mktemp -d "$prefix/.staging.XXXXXX")"
trap 'rm -rf "$work" "$stage"' EXIT
if [[ -n "${OPENCODE_RUST_VERSION:-}" ]]; then
  tag="v${OPENCODE_RUST_VERSION#v}"
else
  tag="$(curl --fail --silent --show-error --location --max-time 20 -H 'Accept: application/vnd.github+json' "$api" | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')"
fi
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+-rs\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || { echo 'Invalid release tag' >&2; exit 1; }
archive="opencode-rs-${tag}-${platform}.tar.gz"
for asset in "$archive" SHA256SUMS SHA256SUMS.sig; do
  curl --fail --silent --show-error --location --retry 2 --max-time 300 "$base/$tag/$asset" -o "$work/$asset"
done
python3 - "$work" "$trusted_key" "$archive" <<'PY'
import base64,hashlib,pathlib,sys
p=pathlib.Path(sys.argv[1]); key=bytes.fromhex(sys.argv[2]); name=sys.argv[3]
sums=(p/'SHA256SUMS').read_bytes(); sig=base64.b64decode((p/'SHA256SUMS.sig').read_text().strip(),validate=True)
if len(sig)!=72 or sig[:8]!=hashlib.sha256(key).digest()[:8]: raise SystemExit('Invalid signature header/key ID')
(p/'signature.bin').write_bytes(sig[8:]); (p/'public.der').write_bytes(bytes.fromhex('302a300506032b6570032100')+key)
entries={}
for line in sums.decode().splitlines():
 digest,sep,filename=line.partition('  ')
 if not sep or not filename or filename in entries or len(digest)!=64: raise SystemExit('Invalid SHA256SUMS')
 entries[filename]=digest
if name not in entries or hashlib.sha256((p/name).read_bytes()).hexdigest()!=entries[name]: raise SystemExit('Archive SHA-256 mismatch')
PY
openssl pkeyutl -verify -pubin -inkey "$work/public.der" -keyform DER -rawin -in "$work/SHA256SUMS" -sigfile "$work/signature.bin" >/dev/null || { echo 'Release signature verification failed' >&2; exit 1; }
python3 - "$work/$archive" "$tag" "$platform" "$stage" <<'PY'
import pathlib,sys,tarfile
archive,tag,platform,dest=sys.argv[1:];root=f'opencode-rs-{tag}-{platform}'
required={'opencode-rs','opencode-rs-codemode-bun-worker','opencode-rs-bun-fetch-worker','LICENSE','LICENSE-opencode','VERSION'}
with tarfile.open(archive,'r:gz') as t:
 members=t.getmembers();names=[m.name.removeprefix('./') for m in members]
 if len(members)>20 or not members: raise SystemExit('Invalid archive entry count')
 found=set()
 for m,name in zip(members,names):
  parts=pathlib.PurePosixPath(name).parts
  if not parts or parts[0]!=root or '..' in parts or pathlib.PurePosixPath(name).is_absolute() or not (m.isfile() or m.isdir()): raise SystemExit('Unsafe archive entry')
  if m.isfile():
   if len(parts)!=2 or parts[1] not in required or parts[1] in found: raise SystemExit('Unexpected or duplicate archive file')
   found.add(parts[1])
 if found!=required: raise SystemExit('Missing required archive files')
 target=pathlib.Path(dest)/root
 target.mkdir(parents=True,exist_ok=True)
 for m,name in zip(members,names):
  if m.isfile():
   output=target/pathlib.PurePosixPath(name).name
   with t.extractfile(m) as source, output.open('wb') as sink:
    import shutil
    shutil.copyfileobj(source,sink)
   if output.name in {'opencode-rs','opencode-rs-codemode-bun-worker','opencode-rs-bun-fetch-worker'}: output.chmod(0o755)
PY
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" ]]; then mkdir -p "$HOME/.local/bin"; fi
# Do not overwrite an unrelated executable or symlink in the user bin directory.
launcher="$HOME/.local/bin/opencode-rs"
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" && ( -e "$launcher" || -L "$launcher" ) ]]; then
  if [[ ! -L "$launcher" || "$(readlink "$launcher")" != "$prefix/current/opencode-rs" ]]; then
    echo "Refusing to replace existing executable: $launcher" >&2
    exit 1
  fi
fi
# Never overwrite a package-manager-managed installation. Keep versioned bundles.
version_dir="$prefix/$tag"
if [[ ! -e "$version_dir" ]]; then
  mv "$stage/opencode-rs-$tag-$platform" "$version_dir"
fi
[[ -x "$version_dir/opencode-rs" ]] || { echo "Installed bundle is incomplete: $version_dir" >&2; exit 1; }
ln -sfn "$version_dir" "$prefix/current.new"
mv -f "$prefix/current.new" "$prefix/current"
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" ]]; then
  ln -sfn "$prefix/current/opencode-rs" "$launcher"
fi
echo "Installed $tag."
