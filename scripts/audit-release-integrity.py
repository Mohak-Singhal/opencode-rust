#!/usr/bin/env python3
"""Static release integrity gate, safe to run without production signing keys."""
from pathlib import Path
import json
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]

def main():
    version_text = (ROOT/'crates/opencode-rs/src/release/version.rs').read_text()
    match = re.search(r'pub const APP_VERSION: &str = "([^"]+)";', version_text)
    assert match, 'Missing APP_VERSION'
    version = match.group(1)
    assert re.fullmatch(r'\d+\.\d+\.\d+-rs\.\d+',version), 'Invalid APP_VERSION'
    workflow=(ROOT/'.github/workflows/release-production.yml').read_text()
    assert 'bun-version: 1.4.4' in workflow, 'Initial release must pin Bun 1.4.4'
    assert 'SHA256SUMS.sig' in workflow and 'release-manifest.json' in workflow
    assert 'OPENCODE_RS_RELEASE_PUBKEY' in workflow
    assert 'environment: production-release' in workflow
    assert 'opencode-rs-${tag}-${PLATFORM}' in workflow
    npm=json.loads((ROOT/'packaging/npm/package.json').read_text())
    assert npm['name']=='opencode-rs' and npm['version']==version
    assert npm['homepage']=='https://opencode-rs.github.io/'
    installers=[(ROOT/'install.sh').read_text(),(ROOT/'packaging/npm/install.sh').read_text()]
    keys=[re.search(r"trusted_key='([a-f0-9]{64})'",s).group(1) for s in installers]
    assert len(set(keys))==1, 'Installer keys differ'
    for script in installers:
        assert 'SHA256SUMS.sig' in script and 'openssl pkeyutl -verify' in script
        assert 'opencode-rs-codemode-bun-worker' in script and 'opencode-rs-bun-fetch-worker' in script
    print(f'PASS release integrity: version={version}, pinned public key matches, signed assets and workers configured')

if __name__=='__main__':main()
