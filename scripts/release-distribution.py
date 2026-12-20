#!/usr/bin/env python3
"""Validate a published signed release and generate distribution metadata.

No publishing or network writes. All generated files are confined to --output.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import subprocess
import urllib.request

REPO = 'Mohak-Singhal/opencode-rust'
KEY = 'd2e2d391f5c3a9acb6dbd7505512ce20431d6e86564d1417fc8906bddcd9849c'

def fetch(url):
    req=urllib.request.Request(url,headers={'User-Agent':'opencode-rs-release-distribution','Accept':'application/vnd.github+json'})
    with urllib.request.urlopen(req,timeout=60) as resp:
        return resp.read()

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--version',required=True)
    parser.add_argument('--output',required=True,type=Path)
    args=parser.parse_args()
    version=args.version
    if not re.fullmatch(r'\d+\.\d+\.\d+-rs\.\d+',version):
        parser.error('invalid stable version')
    tag=f'v{version}'
    def version_key(v):
        m=re.fullmatch(r'(\d+)\.(\d+)\.(\d+)-rs\.(\d+)',v or '')
        return tuple(int(x) for x in m.groups()) if m else None
    # Anti-regression: never move a distribution channel backward.
    latest=json.loads(fetch(f'https://api.github.com/repos/{REPO}/releases/latest'))
    if version_key(version) is None or version_key(version) < version_key(latest.get('tag_name','').removeprefix('v')):
        raise SystemExit(f'Refusing to distribute {version}: older than latest GitHub release {latest.get("tag_name")}')
    try:
        npm_latest=json.loads(fetch('https://registry.npmjs.org/opencode-rs/latest')).get('version')
    except Exception as e:
        raise SystemExit(f'Could not read npm latest version; refusing to distribute: {e}')
    if version_key(version) < version_key(npm_latest):
        raise SystemExit(f'Refusing to distribute {version}: older than npm latest {npm_latest}')
    release=json.loads(fetch(f'https://api.github.com/repos/{REPO}/releases/tags/{tag}'))
    if release.get('draft') or release.get('prerelease') or release.get('tag_name')!=tag:
        raise SystemExit('Release is not public stable')
    assets={a['name']:a for a in release['assets']}
    required=['SHA256SUMS','SHA256SUMS.sig','release-manifest.json']+[f'opencode-rs-{tag}-{platform}.tar.gz' for platform in ('darwin-arm64','linux-x64')]
    if not set(required)<=assets.keys():
        raise SystemExit(f'Missing assets: {set(required)-assets.keys()}')
    def asset(name): return fetch(assets[name]['browser_download_url'])
    checksums=asset('SHA256SUMS')
    signature=base64.b64decode(asset('SHA256SUMS.sig').strip(),validate=True)
    key=bytes.fromhex(KEY)
    if len(signature)!=72 or signature[:8]!=hashlib.sha256(key).digest()[:8]:
        raise SystemExit('Invalid signature header')
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        (root/'key.der').write_bytes(bytes.fromhex('302a300506032b6570032100')+key)
        (root/'sig').write_bytes(signature[8:])
        (root/'checksums').write_bytes(checksums)
        subprocess.run(['openssl','pkeyutl','-verify','-pubin','-inkey',str(root/'key.der'),'-keyform','DER','-rawin','-in',str(root/'checksums'),'-sigfile',str(root/'sig')],check=True,capture_output=True)
    manifest=json.loads(asset('release-manifest.json'))
    if manifest.get('tag')!=tag: raise SystemExit('Manifest tag mismatch')
    entries={line.split('  ',1)[1]:line.split('  ',1)[0] for line in checksums.decode().splitlines()}
    expected={}
    for platform in ('darwin-arm64','linux-x64'):
        name=f'opencode-rs-{tag}-{platform}.tar.gz'
        sha=entries.get(name)
        if not sha or not re.fullmatch('[a-f0-9]{64}',sha): raise SystemExit(f'Missing checksum {name}')
        matching=[a for a in manifest['artifacts'] if a['name']==name]
        if len(matching)!=1 or matching[0]['sha256']!=sha or matching[0]['size']!=assets[name]['size']:
            raise SystemExit(f'Manifest mismatch {name}')
        expected[platform]=sha
    args.output.mkdir(parents=True,exist_ok=True)
    formula=f'''class OpencodeRs < Formula
  desc "Independent Rust port of OpenCode"
  homepage "https://opencode-rs.github.io/"
  version "{version}"
  license "MIT"
  on_macos do
    on_arm do
      url "https://github.com/{REPO}/releases/download/{tag}/opencode-rs-{tag}-darwin-arm64.tar.gz"
      sha256 "{expected['darwin-arm64']}"
    end
  end
  on_linux do
    on_intel do
      url "https://github.com/{REPO}/releases/download/{tag}/opencode-rs-{tag}-linux-x64.tar.gz"
      sha256 "{expected['linux-x64']}"
    end
  end
  def install
    # Homebrew strips a single top-level archive directory; tolerate both
    # layouts (files at buildpath root, or still inside the named folder).
    root = Dir["opencode-rs-v*-*"].find {{ |path| File.directory?(path) }}
    cd(root || ".") do
      bin.install "opencode-rs", "opencode-rs-codemode-bun-worker", "opencode-rs-bun-fetch-worker"
      pkgshare.install "LICENSE", "LICENSE-opencode"
    end
  end
  test do
    assert_match "opencode-rs v{version}", shell_output("#{{bin}}/opencode-rs --version")
  end
end
'''
    (args.output/'opencode-rs.rb').write_text(formula)
    (args.output/'distribution.json').write_text(json.dumps({'version':version,'tag':tag,'release_url':release['html_url'],'sha256':expected,'signature_verified':True,'channels_verified':{'github_release':True,'npm':False,'bun':False,'homebrew_tap':False}},indent=2)+'\n')
    print(f'Verified {tag}; generated formula and metadata')

if __name__=='__main__': main()
