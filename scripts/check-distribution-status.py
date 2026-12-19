#!/usr/bin/env python3
"""Non-mutating distribution readiness check; no credentials required."""
import json
from pathlib import Path
import re
import urllib.request
ROOT=Path(__file__).resolve().parents[1]
version=json.loads((ROOT/'packaging/npm/package.json').read_text())['version']
assert re.fullmatch(r'\d+\.\d+\.\d+-rs\.\d+',version)
url='https://api.github.com/repos/Mohak-Singhal/opencode-rust/releases/tags/v'+version
try:
 with urllib.request.urlopen(urllib.request.Request(url,headers={'User-Agent':'opencode-rs-distribution-check'}),timeout=15) as response: release=json.load(response)
except Exception as exc:
 print('RELEASE_NOT_VERIFIED',str(exc));raise SystemExit(2)
assert not release.get('draft') and not release.get('prerelease'), 'Release is not public stable'
assets={x['name'] for x in release['assets']}
required={f'opencode-rs-v{version}-{platform}.tar.gz' for platform in ('darwin-arm64','linux-x64')}|{'SHA256SUMS','SHA256SUMS.sig','release-manifest.json'}
assert required<=assets, f'Missing assets: {required-assets}'
print('PUBLIC_RELEASE_VERIFIED',version)
