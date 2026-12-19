import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("generator", Path(__file__).with_name("generate-package-manifests.py"))
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

class PackagingTests(unittest.TestCase):
    def make_archive(self, folder, platform, version="2.6.3-rs.1", omit=None):
        path = folder / f"opencode-rs-v{version}-{platform}.tar.gz"
        root = f"opencode-rs-v{version}-{platform}"
        with tarfile.open(path, "w:gz") as tar:
            for name in sorted(mod.REQUIRED - ({omit} if omit else set())):
                data = b"test"
                info = tarfile.TarInfo(f"{root}/{name}")
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        return path
    def test_checksums_and_generation(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            linux = self.make_archive(folder, "linux-x64")
            mac = self.make_archive(folder, "darwin-arm64")
            repo = Path(__file__).resolve().parents[1]
            mod.generate(repo, "2.6.3-rs.1", linux, mac, folder / "out")
            aur = (folder / "out/aur-bin/PKGBUILD").read_text()
            brew = (folder / "out/homebrew/Formula/opencode-rust.rb").read_text()
            self.assertIn("Mohak-Singhal", aur)
            self.assertIn("sha256", brew)
            self.assertNotIn("REPLACE_WITH_", aur + brew)
    def test_rejects_missing_files(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            path = self.make_archive(folder, "linux-x64", omit="opencode-rs")
            with self.assertRaises(ValueError):
                mod.verified_sha(path, "linux-x64", "2.6.3-rs.1")
    def test_rejects_missing_archive(self):
        with self.assertRaises(ValueError):
            mod.verified_sha(Path("/nonexistent/release.tar.gz"), "linux-x64", "2.6.3-rs.1")

if __name__ == "__main__":
    unittest.main()
