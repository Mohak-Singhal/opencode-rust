#!/usr/bin/env python3
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "bump-version.py"
FILES = [
    "crates/opencode-rs/src/release/version.rs",
    "packaging/npm/package.json",
    "packaging/homebrew/opencode-rust.rb.template",
    "packaging/homebrew/core/opencode-rs.rb.template",
    "site/index.html",
    "Cargo.toml",
]


def make_fixture(dst):
    for rel in FILES:
        src = ROOT / rel
        target = dst / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        text = src.read_text()
        # Normalize every fixture to rs.2 so the test is independent of the
        # repository's current version.
        import re

        text = re.sub(r"\d+\.\d+\.\d+-rs\.\d+", "2.6.3-rs.2", text)
        text = re.sub(r'^version = "\d+\.\d+\.\d+"', 'version = "2.6.3"', text, count=1, flags=re.M)
        target.write_text(text)


class BumpVersionTests(unittest.TestCase):
    def run_script(self, root, *extra):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(root), "--skip-cargo", "--skip-changelog", *extra],
            capture_output=True, text=True,
        )

    def test_patch_bumps_rs_only(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fixture(root)
            r = self.run_script(root, "--mode", "patch")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn('"version": "2.6.3-rs.3"', r.stdout)
            self.assertIn('"2.6.3-rs.3"', (root / FILES[0]).read_text().split("APP_VERSION")[1][:60])
            self.assertIn('"version": "2.6.3-rs.3"', (root / FILES[1]).read_text())
            tpl = (root / FILES[2]).read_text()
            self.assertIn("v2.6.3-rs.3", tpl)
            self.assertNotIn("rs.2", tpl)
            core = (root / FILES[3]).read_text()
            self.assertIn("v2.6.3-rs.3.tar.gz", core)
            self.assertIn("REPLACE_WITH_VERIFIED_SOURCE_SHA256", core)
            self.assertIn('version = "2.6.3"', (root / "Cargo.toml").read_text())
            # Idempotence/consistency: --check passes at the new version.
            r2 = self.run_script(root, "--check")
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)

    def test_upstream_patch_resets_rs_and_updates_cargo(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fixture(root)
            r = self.run_script(root, "--mode", "upstream-patch")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn('"version": "2.6.4-rs.1"', r.stdout)
            self.assertIn('version = "2.6.4"', (root / "Cargo.toml").read_text())

    def test_check_detects_skew(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            make_fixture(root)
            pkg = root / FILES[1]
            pkg.write_text(pkg.read_text().replace("2.6.3-rs.2", "2.6.3-rs.9"))
            r = self.run_script(root, "--check")
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("package.json", r.stdout)


if __name__ == "__main__":
    unittest.main()
