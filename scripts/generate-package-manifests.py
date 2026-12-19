#!/usr/bin/env python3
"""Generate checksummed AUR binary PKGBUILD and Homebrew tap formula from verified release archives.

No publishing. Refuses missing archives or incomplete platform coverage.
"""
import argparse
import hashlib
from pathlib import Path
import re
import tarfile

REQUIRED = {"opencode-rs", "opencode-rs-codemode-bun-worker", "opencode-rs-bun-fetch-worker", "LICENSE", "LICENSE-opencode"}

def verified_sha(path, platform, version):
    expected_root = f"opencode-rs-v{version}-{platform}"
    if not path.is_file():
        raise ValueError(f"Missing release archive: {path}")
    with tarfile.open(path, "r:gz") as archive:
        members = archive.getmembers()
        roots = set()
        files = set()
        for member in members:
            parts = Path(member.name).parts
            if not parts or parts[0] != expected_root or ".." in parts or not (member.isfile() or member.isdir()) or member.issym() or member.islnk():
                raise ValueError(f"Unsafe or unexpected archive entry: {member.name}")
            roots.add(parts[0])
            if member.isfile() and len(parts) == 2:
                files.add(parts[1])
        if roots != {expected_root} or not REQUIRED <= files:
            raise ValueError(f"Archive missing required files: {REQUIRED - files}")
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()

def generate(repo, version, linux, mac, output):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-rs\.[0-9]+", version):
        raise ValueError("Expected version N.N.N-rs.N")
    linux_sha = verified_sha(linux, "linux-x64", version)
    mac_sha = verified_sha(mac, "darwin-arm64", version)
    aur_version = version.replace("-", "_").replace("rs.", "rs.")
    aur = (repo / "packaging/aur/PKGBUILD.template").read_text()
    aur = aur.replace("2.6.3_rs.1", aur_version).replace("2.6.3-rs.1", version)
    aur = aur.replace("REPLACE_WITH_VERIFIED_ARCHIVE_SHA256", linux_sha)
    brew = (repo / "packaging/homebrew/opencode-rust.rb.template").read_text()
    brew = brew.replace("2.6.3-rs.1", version)
    # First placeholder belongs to macOS, second to Linux.
    brew = brew.replace("REPLACE_WITH_VERIFIED_ARCHIVE_SHA256", mac_sha, 1)
    brew = brew.replace("REPLACE_WITH_VERIFIED_ARCHIVE_SHA256", linux_sha, 1)
    if "REPLACE_WITH_" in aur + brew or "PROJECT_OWNER" in aur + brew:
        raise ValueError("Unresolved package placeholders")
    (output / "aur-bin").mkdir(parents=True, exist_ok=True)
    (output / "homebrew" / "Formula").mkdir(parents=True, exist_ok=True)
    (output / "aur-bin/PKGBUILD").write_text(aur)
    (output / "homebrew/Formula/opencode-rust.rb").write_text(brew)
    print(f"Generated AUR binary PKGBUILD and Homebrew formula in {output}")
    print(f"linux-x64 SHA256: {linux_sha}")
    print(f"darwin-arm64 SHA256: {mac_sha}")

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--version", required=True)
    ap.add_argument("--linux-archive", type=Path, required=True)
    ap.add_argument("--mac-archive", type=Path, required=True)
    ap.add_argument("--output", type=Path, required=True)
    args = ap.parse_args()
    generate(Path(__file__).resolve().parents[1], args.version, args.linux_archive, args.mac_archive, args.output)

if __name__ == "__main__":
    main()
