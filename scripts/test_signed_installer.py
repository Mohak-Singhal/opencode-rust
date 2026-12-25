#!/usr/bin/env python3
"""Offline signed installer test using a temporary test-only Ed25519 keypair."""
import base64
import hashlib
import io
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]

class InstallerTests(unittest.TestCase):
    def test_signed_install_and_reject_modified_archive(self):
        with tempfile.TemporaryDirectory(prefix='opencode-install-test-') as temp:
            p = Path(temp)
            tag = 'v2.6.3-rs.1'
            machine = platform.machine()
            system = platform.system()
            plat = {'Darwin': {'arm64': 'darwin-arm64'}, 'Linux': {'x86_64': 'linux-x64'}}.get(system, {}).get(machine)
            if not plat:
                self.skipTest('Unsupported platform for installer test')
            name = f'opencode-rs-{tag}-{plat}.tar.gz'
            root = name.removesuffix('.tar.gz')
            assets = p / 'assets'
            assets.mkdir()
            with tarfile.open(assets / name, 'w:gz') as archive:
                for filename in ['opencode-rs','opencode-rs-codemode-bun-worker','opencode-rs-bun-fetch-worker','LICENSE','LICENSE-opencode','VERSION']:
                    data = (b'#!/bin/sh\necho mock-version\n' if filename == 'opencode-rs' else b'test fixture')
                    info = tarfile.TarInfo(f'{root}/{filename}')
                    info.mode = 0o755 if filename.startswith('opencode-rs') else 0o644
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
            key = p / 'key.pem'
            public = p / 'pub.der'
            openssl_bin = None
            for cand in [os.environ.get('OPENSSL_BIN', ''), '/opt/homebrew/opt/openssl@3/bin/openssl', '/usr/local/opt/openssl@3/bin/openssl', 'openssl']:
                if not cand:
                    continue
                try:
                    probe = subprocess.run([cand, 'version'], capture_output=True, text=True)
                except FileNotFoundError:
                    continue
                if probe.returncode == 0 and probe.stdout.startswith('OpenSSL '):
                    openssl_bin = cand
                    break
            if openssl_bin:
                subprocess.run([openssl_bin,'genpkey','-algorithm','ED25519','-out',str(key)],check=True,capture_output=True)
                subprocess.run([openssl_bin,'pkey','-in',str(key),'-pubout','-outform','DER','-out',str(public)],check=True,capture_output=True)
                pubhex = public.read_bytes()[-32:].hex()
                sums = hashlib.sha256((assets / name).read_bytes()).hexdigest() + '  ' + name + '\n'
                (assets / 'SHA256SUMS').write_text(sums)
                subprocess.run([openssl_bin,'pkeyutl','-sign','-inkey',str(key),'-rawin','-in',str(assets/'SHA256SUMS'),'-out',str(p/'signature')],check=True,capture_output=True)
                sig_raw = (p/'signature').read_bytes()
            else:
                sums = hashlib.sha256((assets / name).read_bytes()).hexdigest() + '  ' + name + '\n'
                (assets / 'SHA256SUMS').write_text(sums)
                pubhex = subprocess.check_output(['node', '-e', """
const crypto = require('node:crypto'), fs = require('node:fs');
const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
const spki = publicKey.export({ format: 'der', type: 'spki' });
const sig = crypto.sign(null, fs.readFileSync(process.argv[1]), privateKey);
fs.writeFileSync(process.argv[2], sig);
process.stdout.write(spki.subarray(-32).toString('hex'));
""", str(assets/'SHA256SUMS'), str(p/'signature')], text=True).strip()
                sig_raw = (p/'signature').read_bytes()
            sig = hashlib.sha256(bytes.fromhex(pubhex)).digest()[:8] + sig_raw
            (assets/'SHA256SUMS.sig').write_text(base64.b64encode(sig).decode()+'\n')
            installer = p / 'install.sh'
            installer.write_text((ROOT/'install.sh').read_text().replace('trusted_key=\'' + (ROOT/'install.sh').read_text().split("trusted_key='")[1].split("'")[0] + "'", "trusted_key='"+pubhex+"'"))
            curl = p / 'curl'
            curl.write_text('''#!/bin/sh
out=''
while [ "$#" -gt 0 ]; do
  if [ "$1" = '-o' ]; then shift; out="$1"; fi
  shift
done
case "$out" in
  */SHA256SUMS|*/SHA256SUMS.sig|*.tar.gz) cp "$MOCK_ASSETS/${out##*/}" "$out" ;;
  *) exit 2 ;;
esac
''')
            curl.chmod(0o755)
            env = dict(os.environ, HOME=str(p/'home'), OPENCODE_RUST_VERSION=tag, MOCK_ASSETS=str(assets), PATH=str(p)+os.pathsep+os.environ['PATH'])
            (p/'home').mkdir()
            def run():
                return subprocess.run(['bash',str(installer)],env=env,capture_output=True,text=True)
            # Existing unrelated launchers must never be replaced.
            userbin = p/'home/.local/bin'
            userbin.mkdir(parents=True)
            foreign = userbin/'opencode-rs'
            foreign.write_text('foreign executable')
            refused = run()
            self.assertNotEqual(refused.returncode, 0)
            self.assertEqual(foreign.read_text(), 'foreign executable')
            foreign.unlink()
            result = run()
            self.assertEqual(result.returncode,0,result.stderr)
            binary = p/'home/.local/share/opencode-rust/current/opencode-rs'
            self.assertTrue(binary.exists())
            for worker in ["opencode-rs-codemode-bun-worker", "opencode-rs-bun-fetch-worker"]:
                self.assertTrue((binary.parent / worker).exists())
            self.assertEqual(subprocess.check_output([str(binary)],text=True).strip(),'mock-version')
            # A changed archive must fail before a fresh installation.
            with (assets/name).open('ab') as stream:stream.write(b'tampered')
            (p/'home/.local/share/opencode-rust'/tag).rename(p/'home/.local/share/opencode-rust/old')
            result = run()
            self.assertNotEqual(result.returncode,0)
            self.assertFalse((p/'home/.local/share/opencode-rust'/tag).exists())

if __name__ == '__main__':unittest.main()
