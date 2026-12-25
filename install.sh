#!/usr/bin/env bash
# Install a signed OpenCode Rust release into a user-owned directory.
set -euo pipefail
repo="${OPENCODE_RUST_REPOSITORY:-Mohak-Singhal/opencode-rust}"
base="${OPENCODE_RUST_BASE_URL:-https://github.com/${repo}/releases/download}"
api="https://api.github.com/repos/${repo}/releases/latest"
platform=""
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) platform=darwin-arm64 ;;
  Linux:x86_64) platform=linux-x64 ;;
  *) echo 'Unsupported OS/architecture; supported: macOS arm64, Linux x86_64' >&2; exit 1 ;;
esac
for cmd in curl python3 tar; do command -v "$cmd" >/dev/null || { echo "Missing dependency: $cmd" >&2; exit 1; }; done
# Pin the public key in this installer; do not trust a key downloaded with the release.
trusted_key='d2e2d391f5c3a9acb6dbd7505512ce20431d6e86564d1417fc8906bddcd9849c'
[[ "$trusted_key" =~ ^[0-9a-fA-F]{64}$ ]] || { echo 'Installer has no trusted signing key configured' >&2; exit 1; }
work="$(mktemp -d)"
prefix="${OPENCODE_RUST_INSTALL_DIR:-$HOME/.local/share/opencode-rust}"
mkdir -p "$prefix"
# Stage on the same filesystem as the target so the final rename is atomic.
stage="$(mktemp -d "$prefix/.staging.XXXXXX")"
backup=""
cleanup() {
  rm -rf "$work" "$stage"
  if [[ -n "$backup" && -d "$backup" ]]; then
    rm -rf "$backup"
  fi
}
trap cleanup EXIT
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
# Verify Ed25519 signature: prefer OpenSSL (non-LibreSSL), fall back to Node crypto,
# then pure-Python RFC 8032 Ed25519 verification so stock macOS LibreSSL never breaks verification.
find_ed25519_openssl() {
  for cand in "$(command -v openssl 2>/dev/null || true)" /opt/homebrew/opt/openssl@3/bin/openssl /usr/local/opt/openssl@3/bin/openssl; do
    if [[ -n "$cand" && -x "$cand" ]] && "$cand" version 2>/dev/null | grep -q '^OpenSSL '; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}
if openssl_bin="$(find_ed25519_openssl)"; then
  PATH="$(dirname "$openssl_bin"):$PATH" openssl pkeyutl -verify -pubin -inkey "$work/public.der" -keyform DER -rawin -in "$work/SHA256SUMS" -sigfile "$work/signature.bin" >/dev/null || { echo 'Release signature verification failed' >&2; exit 1; }
elif command -v node >/dev/null 2>&1; then
  node - "$work/public.der" "$work/SHA256SUMS" "$work/signature.bin" <<'NODE' || { echo 'Release signature verification failed' >&2; exit 1; }
const crypto = require('node:crypto');
const fs = require('node:fs');
const [pubDer, msgFile, sigFile] = process.argv.slice(2);
const pub = crypto.createPublicKey({ key: fs.readFileSync(pubDer), format: 'der', type: 'spki' });
const ok = crypto.verify(null, fs.readFileSync(msgFile), pub, fs.readFileSync(sigFile));
if (!ok) process.exit(1);
NODE
else
  python3 - "$trusted_key" "$work/SHA256SUMS" "$work/signature.bin" <<'PY' || { echo 'Release signature verification failed' >&2; exit 1; }
import hashlib, pathlib, sys
p = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
d = (-121665 * pow(121666, p - 2, p)) % p
I = pow(2, (p - 1) // 4, p)
def inv(x): return pow(x, p - 2, p)
def xrecover(y):
    xx = (y * y - 1) * inv(d * y * y + 1) % p
    x = pow(xx, (p + 3) // 8, p)
    if (x * x - xx) % p != 0: x = (x * I) % p
    if (x * x - xx) % p != 0: raise ValueError('bad point')
    return p - x if x % 2 else x
def edwards_add(P, Q):
    x1, y1, z1, t1 = P; x2, y2, z2, t2 = Q
    A = ((y1 - x1) * (y2 - x2)) % p; B = ((y1 + x1) * (y2 + x2)) % p
    C = (2 * d * t1 * t2) % p; D = (2 * z1 * z2) % p
    E = (B - A) % p; F = (D - C) % p; G = (D + C) % p; H = (B + A) % p
    return ((E * F) % p, (G * H) % p, (F * G) % p, (E * H) % p)
def scalarmult(P, e):
    Q = (0, 1, 1, 0)
    while e > 0:
        if e & 1: Q = edwards_add(Q, P)
        P = edwards_add(P, P); e >>= 1
    return Q
def decodepoint(s):
    y = int.from_bytes(s, 'little') & ((1 << 255) - 1)
    if y >= p: raise ValueError('bad y')
    x = xrecover(y)
    if (x & 1) != (s[31] >> 7): x = p - x
    return (x, y, 1, (x * y) % p)
def encodepoint(P):
    x, y, z, _ = P; zi = inv(z)
    x = (x * zi) % p; y = (y * zi) % p
    return (y | ((x & 1) << 255)).to_bytes(32, 'little')
By = (4 * inv(5)) % p
Bx = xrecover(By)
B = (Bx, By, 1, (Bx * By) % p)
pk = bytes.fromhex(sys.argv[1])
msg = pathlib.Path(sys.argv[2]).read_bytes()
sig = pathlib.Path(sys.argv[3]).read_bytes()
if len(sig) != 64: raise SystemExit(1)
R_bytes, S_bytes = sig[:32], sig[32:]
S = int.from_bytes(S_bytes, 'little')
if S >= L: raise SystemExit(1)
A = decodepoint(pk); R = decodepoint(R_bytes)
h = int.from_bytes(hashlib.sha512(R_bytes + pk + msg).digest(), 'little') % L
if encodepoint(scalarmult(B, S)) != encodepoint(edwards_add(R, scalarmult(A, h))):
    raise SystemExit(1)
PY
fi
python3 - "$work/$archive" "$tag" "$platform" "$stage" <<'PY'
import pathlib,shutil,sys,tarfile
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
    shutil.copyfileobj(source,sink)
   if output.name in {'opencode-rs','opencode-rs-codemode-bun-worker','opencode-rs-bun-fetch-worker'}: output.chmod(0o755)
PY
staged_bundle="$stage/opencode-rs-$tag-$platform"
for bin_name in opencode-rs opencode-rs-codemode-bun-worker opencode-rs-bun-fetch-worker; do
  [[ -x "$staged_bundle/$bin_name" ]] || { echo "Staged bundle is incomplete: missing $bin_name" >&2; exit 1; }
done
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" ]]; then mkdir -p "$HOME/.local/bin"; fi
# Do not overwrite an unrelated executable or symlink in the user bin directory.
launcher="$HOME/.local/bin/opencode-rs"
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" && ( -e "$launcher" || -L "$launcher" ) ]]; then
  if [[ ! -L "$launcher" || "$(readlink "$launcher")" != "$prefix/current/opencode-rs" ]]; then
    echo "Refusing to replace existing executable: $launcher" >&2
    exit 1
  fi
fi
# Transactionally install or replace the versioned bundle with rollback on failure.
version_dir="$prefix/$tag"
if [[ -e "$version_dir" ]]; then
  backup="$prefix/.backup-${tag}.$$"
  mv "$version_dir" "$backup"
fi
if ! mv "$staged_bundle" "$version_dir"; then
  if [[ -n "$backup" && -e "$backup" ]]; then
    mv "$backup" "$version_dir" || true
    backup=""
  fi
  echo "Failed to place verified bundle at $version_dir" >&2
  exit 1
fi
for bin_name in opencode-rs opencode-rs-codemode-bun-worker opencode-rs-bun-fetch-worker; do
  if [[ ! -x "$version_dir/$bin_name" ]]; then
    rm -rf "$version_dir"
    if [[ -n "$backup" && -e "$backup" ]]; then
      mv "$backup" "$version_dir" || true
      backup=""
    fi
    echo "Installed bundle is incomplete: $version_dir/$bin_name" >&2
    exit 1
  fi
done
ln -sfn "$version_dir" "$prefix/current.new"
mv -f "$prefix/current.new" "$prefix/current"
if [[ -n "$backup" && -e "$backup" ]]; then
  rm -rf "$backup"
  backup=""
fi
if [[ "${OPENCODE_RS_SKIP_BIN_LINK:-0}" != "1" ]]; then
  ln -sfn "$prefix/current/opencode-rs" "$launcher"
  echo "Installed $tag. Add $HOME/.local/bin to PATH if necessary."
else
  echo "Installed $tag."
fi
