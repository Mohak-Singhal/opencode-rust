import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import unittest
import io
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/release-distribution.py'
SPEC = importlib.util.spec_from_file_location('release_distribution', SCRIPT)
DISTRIBUTION = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(DISTRIBUTION)

class DistributionTests(unittest.TestCase):
    def make_windows_archive(self, *, include_root=False, replacement=None, extra=(), duplicate=False, missing=(), attributes=None):
        root = 'opencode-rs-v2.6.3-rs.4-windows-x64'
        files = {
            'opencode-rs.exe': b'cli',
            'opencode-rs-codemode-bun-worker.exe': b'worker',
            'opencode-rs-bun-fetch-worker.exe': b'fetch',
            'LICENSE': b'mit',
            'LICENSE-opencode': b'mit',
            'VERSION': b'2.6.3-rs.4',
        }
        if replacement:
            files.update(replacement)
        output = io.BytesIO()
        with zipfile.ZipFile(output, 'w') as archive:
            if include_root:
                archive.writestr(zipfile.ZipInfo(root + '/'), b'')
            for name, data in files.items():
                if name in missing:
                    continue
                item = zipfile.ZipInfo(root + '/' + name)
                if attributes and name in attributes:
                    item.external_attr = attributes[name]
                archive.writestr(item, data)
            for name, data, attributes in extra:
                item = zipfile.ZipInfo(name)
                if attributes is not None:
                    item.external_attr = attributes
                archive.writestr(item, data)
            if duplicate:
                archive.writestr(root + '/LICENSE', b'duplicate')
        return output.getvalue()

    def test_windows_archive_accepts_exact_bundle_with_optional_root_directory(self):
        root = 'opencode-rs-v2.6.3-rs.4-windows-x64'
        for include_root in (False, True):
            archive = self.make_windows_archive(include_root=include_root)
            DISTRIBUTION.verify_windows_archive(archive, root, '2.6.3-rs.4')

    def test_windows_archive_rejects_missing_extra_traversal_and_duplicate_entries(self):
        root = 'opencode-rs-v2.6.3-rs.4-windows-x64'
        cases = [
            self.make_windows_archive(missing=('LICENSE-opencode',)),
            self.make_windows_archive(extra=((root + '/extra', b'extra', None),)),
            self.make_windows_archive(extra=(('../escape', b'escape', None),)),
            self.make_windows_archive(duplicate=True),
        ]
        for archive in cases:
            with self.assertRaises(SystemExit):
                DISTRIBUTION.verify_windows_archive(archive, root, '2.6.3-rs.4')

    def test_windows_archive_rejects_symlink_reparse_and_wrong_version(self):
        root = 'opencode-rs-v2.6.3-rs.4-windows-x64'
        cases = [
            self.make_windows_archive(attributes={'LICENSE': 0o120777 << 16}),
            self.make_windows_archive(attributes={'LICENSE': 0x400}),
            self.make_windows_archive(replacement={'VERSION': b'2.6.3-rs.99'}),
        ]
        for archive in cases:
            with self.assertRaises(SystemExit):
                DISTRIBUTION.verify_windows_archive(archive, root, '2.6.3-rs.4')

    def test_rejects_invalid_version_before_network(self):
        with tempfile.TemporaryDirectory() as d:
            r = subprocess.run([sys.executable, str(SCRIPT), '--version', '../../unsafe', '--output', d], capture_output=True, text=True, timeout=10)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn('invalid stable version', r.stderr)
            self.assertEqual(list(pathlib.Path(d).iterdir()), [])

    def test_workflow_requires_signature_verification_before_publish(self):
        workflow = (ROOT / '.github/workflows/distribute-release.yml').read_text()
        self.assertIn('needs: verify', workflow)
        self.assertIn('environment: npm-release', workflow)
        self.assertIn('environment: distribution-release', workflow)
        self.assertIn('id-token: write', workflow)
        self.assertIn('skip existing version', workflow.lower())
        source = SCRIPT.read_text()
        self.assertIn("'openssl','pkeyutl','-verify'", source)
        self.assertIn("matching[0]['sha256']!=sha", source)
        self.assertIn("'windows-x64','.zip'", source)
        self.assertIn("set(entries)!=expected_names", source)
        self.assertIn("hashlib.sha256(archive_bytes).hexdigest()!=sha", source)
        self.assertIn('Malformed or duplicate SHA256SUMS entry', source)
        self.assertIn("item.external_attr & 0x400", source)
        self.assertIn('windows-latest', workflow)
        self.assertIn('for worker in opencode-rs-codemode-bun-worker opencode-rs-bun-fetch-worker', workflow)

    def test_production_signing_requires_all_three_platform_archives(self):
        workflow = (ROOT / '.github/workflows/release-production.yml').read_text()
        self.assertIn('platform: windows-x64', workflow)
        self.assertIn('Package and verify Windows platform archive', workflow)
        self.assertIn('Signed checksum set does not contain exactly the three supported platform archives', workflow)

if __name__ == '__main__': unittest.main()
