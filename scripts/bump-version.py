#!/usr/bin/env python3
"""Compute and apply the next OpenCode Rust release version.

The application version is `<upstream-compat>-rs.<n>` (e.g. `2.6.3-rs.2`).
A `patch` bump increments only the port revision (`rs.2` -> `rs.3`) and never
touches the upstream OpenCode compatibility version. `upstream-patch` and
`upstream-minor` advance the compatibility target and reset the port
revision to `rs.1` (those also update the workspace Cargo version).

Touchpoints kept in sync: APP_VERSION (crates/opencode-rs/src/release/
version.rs), packaging/npm/package.json, the Homebrew templates, the site
JSON-LD softwareVersion, and (only when the compat version changes)
Cargo.toml + Cargo.lock via `cargo update -w`.

Also writes CHANGELOG.md and docs/releases/<tag>.md from `git log` between
the previous tag and HEAD (best effort; --skip-changelog disables).
Idempotent: running again at the target version is a no-op.
"""
import argparse
import datetime
import json
import re
import subprocess
import sys
from pathlib import Path

VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)-rs\.(\d+)$")
APP_VERSION_RE = re.compile(r'pub const APP_VERSION: &str = "([^"]+)";')

FILES = [
    Path("crates/opencode-rs/src/release/version.rs"),
    Path("packaging/npm/package.json"),
    Path("packaging/homebrew/opencode-rust.rb.template"),
    Path("packaging/homebrew/core/opencode-rs.rb.template"),
    Path("site/index.html"),
]


def parse(version):
    m = VERSION_RE.fullmatch(version.strip())
    if not m:
        raise SystemExit(f"invalid application version (expected X.Y.Z-rs.N): {version!r}")
    return tuple(int(x) for x in m.groups())  # major, minor, patch, rs


def fmt(v):
    return f"{v[0]}.{v[1]}.{v[2]}-rs.{v[3]}"


def next_version(current, mode):
    major, minor, patch, rs = current
    if mode == "patch":
        return (major, minor, patch, rs + 1)
    if mode == "upstream-patch":
        return (major, minor, patch + 1, 1)
    if mode == "upstream-minor":
        return (major, minor + 1, 0, 1)
    raise SystemExit(f"unknown bump mode: {mode}")


def read_app_version(root):
    text = (root / FILES[0]).read_text()
    m = APP_VERSION_RE.search(text)
    if not m:
        raise SystemExit("APP_VERSION not found in version.rs")
    return m.group(1)


def check_consistent(root, version):
    """Return list of mismatch descriptions (empty = consistent)."""
    problems = []
    pat = re.compile(r"\d+\.\d+\.\d+-rs\.\d+")
    for rel in FILES:
        path = root / rel
        if not path.exists():
            problems.append(f"missing file: {rel}")
            continue
        text = path.read_text()
        if "version.rs" in str(rel):
            # Doc examples mention historical versions; only the constant counts.
            m = APP_VERSION_RE.search(text)
            found = {m.group(1)} if m else set()
        else:
            found = set(pat.findall(text))
        if not found <= {version} or version not in found:
            problems.append(f"{rel}: expected only {version}, found {sorted(found)}")
    cargo = (root / "Cargo.toml").read_text()
    m = re.search(r'^version = "(\d+\.\d+\.\d+)"', cargo, re.M)
    compat = ".".join(str(x) for x in parse(version)[:3])
    if not m or m.group(1) != compat:
        problems.append(f"Cargo.toml: workspace version must be compat {compat}")
    return problems


def apply_bump(root, old, new, skip_cargo=False):
    old_s, new_s = fmt(old), fmt(new)
    for rel in FILES:
        path = root / rel
        text = path.read_text()
        if "version.rs" in str(rel):
            updated = APP_VERSION_RE.sub(f'pub const APP_VERSION: &str = "{new_s}";', text)
        else:
            updated = re.sub(r"\d+\.\d+\.\d+-rs\.\d+", new_s, text)
        if "core/opencode-rs.rb.template" in str(rel):
            # The source tarball hash is only known after the tag exists;
            # reset it to an explicit placeholder instead of shipping a stale one.
            updated = re.sub(r'sha256 "[0-9a-f]{64}"', 'sha256 "REPLACE_WITH_VERIFIED_SOURCE_SHA256"', updated)
        if updated != text:
            path.write_text(updated)
    if old[:3] != new[:3]:
        cargo = root / "Cargo.toml"
        text = cargo.read_text()
        compat = ".".join(str(x) for x in new[:3])
        updated = re.sub(r'^version = "\d+\.\d+\.\d+"', f'version = "{compat}"', text, count=1, flags=re.M)
        if updated != text:
            cargo.write_text(updated)
        if not skip_cargo:
            subprocess.run(
                ["cargo", "update", "-w"],
                cwd=root, check=False, capture_output=True, text=True, timeout=600,
            )


def changelog_entry(root, prev_tag, new_version):
    tag = f"v{new_version}"
    rng = f"{prev_tag}..HEAD" if prev_tag else "HEAD"
    try:
        log = subprocess.run(
            ["git", "log", "--no-merges", "--pretty=format:%s", rng],
            cwd=root, capture_output=True, text=True, timeout=60,
        )
        lines = [l.strip() for l in log.stdout.splitlines() if l.strip()] if log.returncode == 0 else []
    except Exception:
        lines = []
    date = datetime.date.today().isoformat()
    bullets = "\n".join(f"- {l}" for l in lines[:60]) or "- Release automation update."
    return f"## {tag} ({date})\n\nSigned OpenCode Rust release {tag} (compatibility target {'.'.join(str(x) for x in parse(new_version)[:3])}).\n\n{bullets}\n"


def write_changelog(root, prev_tag, new_version):
    entry = changelog_entry(root, prev_tag, new_version)
    notes = root / "docs" / "releases" / f"v{new_version}.md"
    notes.parent.mkdir(parents=True, exist_ok=True)
    notes.write_text(
        f"# OpenCode Rust v{new_version}\n\n"
        "Signed release. Verify `SHA256SUMS` against `SHA256SUMS.sig` "
        "(Ed25519, pinned key) before installing.\n\n" + entry
    )
    changelog = root / "CHANGELOG.md"
    if changelog.exists() and f"## v{new_version} (" in changelog.read_text():
        return
    body = f"# Changelog\n\nThe application version is `<upstream-compat>-rs.<n>`; only the `rs.` counter moves for routine releases.\n\n"
    prefix = body if not changelog.exists() else ""
    existing = changelog.read_text() if changelog.exists() else ""
    if existing.startswith("# Changelog"):
        # Insert after the header block (first ##).
        idx = existing.find("\n## ")
        head, tail = (existing[: idx + 1], existing[idx + 1:]) if idx >= 0 else (existing, "")
        changelog.write_text(head + entry + ("\n" if tail else "") + tail)
    else:
        changelog.write_text(prefix + entry + ("\n" + existing if existing else ""))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path("."))
    parser.add_argument("--mode", choices=["patch", "upstream-patch", "upstream-minor"], default="patch")
    parser.add_argument("--from-version", help="current version override (default: APP_VERSION)")
    parser.add_argument("--target", help="explicit target version X.Y.Z-rs.N (overrides --mode)")
    parser.add_argument("--prev-tag", default="", help="previous release tag for changelog range")
    parser.add_argument("--check", action="store_true", help="only verify consistency at the target/current version")
    parser.add_argument("--skip-cargo", action="store_true")
    parser.add_argument("--skip-changelog", action="store_true")
    args = parser.parse_args()
    root = args.root

    current_s = args.from_version or read_app_version(root)
    current = parse(current_s)
    if args.check:
        problems = check_consistent(root, current_s)
        if problems:
            print("INCONSISTENT:\n" + "\n".join(problems))
            return 1
        print(json.dumps({"current": current_s, "consistent": True}))
        return 0

    target = parse(args.target) if args.target else next_version(current, args.mode)
    if target <= current:
        raise SystemExit(f"target {fmt(target)} is not newer than current {current_s}")
    apply_bump(root, current, target, skip_cargo=args.skip_cargo)
    if not args.skip_changelog:
        write_changelog(root, args.prev_tag, fmt(target))
    problems = check_consistent(root, fmt(target))
    if problems:
        print("post-bump inconsistencies:\n" + "\n".join(problems), file=sys.stderr)
        return 1
    print(json.dumps({"previous": current_s, "version": fmt(target), "tag": f"v{fmt(target)}"}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
