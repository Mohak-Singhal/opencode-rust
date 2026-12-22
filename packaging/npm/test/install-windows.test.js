'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawnSync} = require('node:child_process');
const {verify, install} = require('../bin/install-windows.js');

function signedFixture(archive = Buffer.from('signed archive'), version = '2.6.3-rs.4') {
  const pair = crypto.generateKeyPairSync('ed25519');
  const publicKey = pair.publicKey.export({format: 'der', type: 'spki'}).subarray(-32);
  const name = `opencode-rs-v${version}-windows-x64.zip`;
  const sums = Buffer.from(`${crypto.createHash('sha256').update(archive).digest('hex')}  ${name}\n`);
  const keyId = crypto.createHash('sha256').update(publicKey).digest().subarray(0, 8);
  const signature = Buffer.concat([keyId, crypto.sign(null, sums, pair.privateKey)]).toString('base64');
  return {archive, name, sums, signature, publicKeyHex: publicKey.toString('hex')};
}

function makeWindowsZip(temp, root, files) {
  const jsonPath = path.join(temp, 'bundle.json');
  const archivePath = path.join(temp, 'bundle.zip');
  const scriptPath = path.join(temp, 'make-zip.ps1');
  const script = `param([string]$Fixture, [string]$Archive)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$items = Get-Content -Raw $Fixture | ConvertFrom-Json
$zip = [System.IO.Compression.ZipFile]::Open($Archive, [System.IO.Compression.ZipArchiveMode]::Create)
try {
  foreach ($item in $items) {
    $entry = $zip.CreateEntry($item.name)
    if ($null -ne $item.attributes) { $entry.ExternalAttributes = [int]([long]$item.attributes) }
    $writer = [System.IO.StreamWriter]::new($entry.Open())
    try { $writer.Write($item.content) } finally { $writer.Dispose() }
  }
} finally { $zip.Dispose() }
`;
  fs.writeFileSync(jsonPath, JSON.stringify(files.map(file => ({name: `${root}/${file.name}`, content: file.content, attributes: file.attributes}))));
  fs.writeFileSync(scriptPath, script);
  fs.rmSync(archivePath, {force: true});
  const result = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-File', scriptPath, jsonPath, archivePath], {encoding: 'utf8', timeout: 30000});
  assert.equal(result.status, 0, result.stderr || result.error?.message);
  return fs.readFileSync(archivePath);
}

test('Windows installer verifies signed archive checksums', () => {
  const fixture = signedFixture();
  assert.doesNotThrow(() => verify(fixture.sums, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex));
});

test('Windows installer rejects modified archives and incorrect checksums', () => {
  const fixture = signedFixture();
  assert.throws(() => verify(fixture.sums, fixture.signature, Buffer.from('modified'), fixture.name, fixture.publicKeyHex), /checksum mismatch/);
  const badSums = Buffer.from(fixture.sums.toString().replace(/^[a-f0-9]/, '0'));
  assert.throws(() => verify(badSums, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex), /signature verification failed/);
});

test('Windows installer rejects invalid and wrong-key signatures', () => {
  const fixture = signedFixture();
  assert.throws(() => verify(fixture.sums, 'not a signature', fixture.archive, fixture.name, fixture.publicKeyHex), /signature header/);
  const other = crypto.generateKeyPairSync('ed25519').publicKey.export({format: 'der', type: 'spki'}).subarray(-32).toString('hex');
  assert.throws(() => verify(fixture.sums, fixture.signature, fixture.archive, fixture.name, other), /signature header/);
});

test('Windows installer rejects missing and duplicate checksum entries', () => {
  const fixture = signedFixture();
  const missing = Buffer.from('');
  const pair = crypto.generateKeyPairSync('ed25519');
  const publicKey = pair.publicKey.export({format: 'der', type: 'spki'}).subarray(-32);
  const duplicateSums = Buffer.from(`${fixture.sums}${fixture.sums}`);
  const duplicateSig = Buffer.concat([crypto.createHash('sha256').update(publicKey).digest().subarray(0, 8), crypto.sign(null, duplicateSums, pair.privateKey)]).toString('base64');
  assert.throws(() => verify(missing, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex), /signature verification failed/);
  assert.throws(() => verify(duplicateSums, duplicateSig, fixture.archive, fixture.name, publicKey.toString('hex')), /duplicate release checksum/);
});

test('Windows installer installs and safely retries and upgrades a signed bundle', {skip: process.platform !== 'win32'}, async () => {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-rs-valid-zip-'));
  const destination = path.join(temp, 'native');
  try {
    const assets = new Map();
    async function installVersion(version, content) {
      const root = `opencode-rs-v${version}-windows-x64`;
      const files = [
        {name: 'opencode-rs.exe', content},
        {name: 'opencode-rs-codemode-bun-worker.exe', content},
        {name: 'opencode-rs-bun-fetch-worker.exe', content},
        {name: 'LICENSE', content: 'MIT'},
        {name: 'LICENSE-opencode', content: 'MIT'},
        {name: 'VERSION', content: version},
      ];
      const fixture = signedFixture(makeWindowsZip(temp, root, files), version);
      assets.set(fixture.name, fixture.archive);
      assets.set('SHA256SUMS', fixture.sums);
      assets.set('SHA256SUMS.sig', Buffer.from(fixture.signature));
      await install(version, destination, {
        trustedPublicKeyHex: fixture.publicKeyHex,
        downloadAsset: async url => assets.get(url.split('/').at(-1)),
      });
    }

    await installVersion('2.6.3-rs.4', 'first bundle');
    await installVersion('2.6.3-rs.4', 'first bundle');
    await installVersion('2.6.3-rs.5', 'upgraded bundle');
    assert.equal(fs.readFileSync(path.join(destination, 'current', 'VERSION'), 'utf8'), '2.6.3-rs.5');
    assert.equal(fs.readFileSync(path.join(destination, 'current', 'opencode-rs.exe'), 'utf8'), 'upgraded bundle');
    assert.equal(fs.readFileSync(path.join(destination, 'v2.6.3-rs.4', 'VERSION'), 'utf8'), '2.6.3-rs.4');
  } finally {
    fs.rmSync(temp, {recursive: true, force: true});
  }
});

test('Windows installer rejects unsafe signed ZIP layouts and preserves current install', {skip: process.platform !== 'win32'}, async t => {
  const version = '2.6.3-rs.4';
  const root = `opencode-rs-v${version}-windows-x64`;
  const required = ['opencode-rs.exe', 'opencode-rs-codemode-bun-worker.exe', 'opencode-rs-bun-fetch-worker.exe', 'LICENSE', 'LICENSE-opencode', 'VERSION'];
  const script = `param([string]$Fixture, [string]$Archive)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$items = Get-Content -Raw $Fixture | ConvertFrom-Json
$zip = [System.IO.Compression.ZipFile]::Open($Archive, [System.IO.Compression.ZipArchiveMode]::Create)
try {
  foreach ($item in $items) {
    $entry = $zip.CreateEntry($item.name)
    if ($null -ne $item.attributes) { $entry.ExternalAttributes = [int]([long]$item.attributes) }
    $writer = [System.IO.StreamWriter]::new($entry.Open())
    try { $writer.Write($item.content) } finally { $writer.Dispose() }
  }
} finally { $zip.Dispose() }
`;
  const cases = [
    ['missing file', items => items.splice(items.findIndex(item => item.name.endsWith('/LICENSE-opencode')), 1)],
    ['unexpected file', items => items.push({name: `${root}/extra.txt`, content: 'extra'})],
    ['path traversal', items => items.push({name: `${root}/../../escape.txt`, content: 'escape'})],
    ['duplicate entry', items => items.push({...items[0]})],
    ['symlink entry', items => { items.find(item => item.name.endsWith('/LICENSE')).attributes = -1610612736; }],
    ['reparse entry', items => { items.find(item => item.name.endsWith('/LICENSE')).attributes = 0x400; }],
    ['wrong version', items => { items.find(item => item.name.endsWith('/VERSION')).content = '2.6.3-rs.99'; }],
  ];

  for (const [label, mutate] of cases) {
    await t.test(label, async () => {
      const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-rs-malicious-zip-'));
      try {
        const source = path.join(temp, 'fixture.json');
        const archivePath = path.join(temp, 'archive.zip');
        const powershell = path.join(temp, 'make-zip.ps1');
        const destination = path.join(temp, 'native');
        const current = path.join(destination, 'current');
        fs.mkdirSync(current, {recursive: true});
        for (const name of required) fs.writeFileSync(path.join(current, name), name === 'VERSION' ? '2.6.3-rs.3' : 'previous bundle');
        const before = Object.fromEntries(required.map(name => [name, fs.readFileSync(path.join(current, name), 'hex')]));
        const items = required.map(name => ({name: `${root}/${name}`, content: name === 'VERSION' ? version : 'bundle file'}));
        mutate(items);
        fs.writeFileSync(source, JSON.stringify(items));
        fs.writeFileSync(powershell, script);
        const zipped = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-File', powershell, source, archivePath], {encoding: 'utf8', timeout: 30000});
        assert.equal(zipped.status, 0, zipped.stderr || zipped.error?.message);
        const fixture = signedFixture(fs.readFileSync(archivePath));
        const assets = {
          [fixture.name]: fixture.archive,
          'SHA256SUMS': fixture.sums,
          'SHA256SUMS.sig': Buffer.from(fixture.signature),
        };
        await assert.rejects(install(version, destination, {
          trustedPublicKeyHex: fixture.publicKeyHex,
          downloadAsset: async url => assets[url.split('/').at(-1)],
        }), /Safe ZIP extraction failed|bundle version mismatch/);
        for (const name of required) assert.equal(fs.readFileSync(path.join(current, name), 'hex'), before[name]);
        assert.equal(fs.existsSync(path.join(destination, `v${version}`)), false);
      } finally {
        fs.rmSync(temp, {recursive: true, force: true});
      }
    });
  }
});
