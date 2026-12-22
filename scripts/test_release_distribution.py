import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/release-distribution.py'

class DistributionTests(unittest.TestCase):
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
