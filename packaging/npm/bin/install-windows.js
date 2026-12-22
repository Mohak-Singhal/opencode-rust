#!/usr/bin/env node
'use strict';

// Windows release installer: verify the pinned Ed25519 signature before extracting.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const {spawnSync} = require('node:child_process');

const pubHex = 'd2e2d391f5c3a9acb6dbd7505512ce20431d6e86564d1417fc8906bddcd9849c';
const repo = 'Mohak-Singhal/opencode-rust';
const expected = [
  'opencode-rs.exe',
  'opencode-rs-codemode-bun-worker.exe',
  'opencode-rs-bun-fetch-worker.exe',
  'LICENSE',
  'LICENSE-opencode',
  'VERSION',
];
const maxDownloadBytes = 1024 * 1024 * 1024;

async function download(url) {
  const response = await fetch(url, {signal: AbortSignal.timeout(300000)});
  if (!response.ok) throw new Error(`Download failed (${response.status}): ${url}`);
  const length = Number(response.headers.get('content-length') || 0);
  if (Number.isFinite(length) && length > maxDownloadBytes) throw new Error('Release asset too large');
  const chunks = [];
  let total = 0;
  for await (const chunk of response.body) {
    total += chunk.length;
    if (total > maxDownloadBytes) throw new Error('Release asset too large');
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function verify(sums, sigText, archive, name, trustedPublicKeyHex = pubHex) {
  if (!/^[a-fA-F0-9]{64}$/.test(trustedPublicKeyHex)) throw new Error('Invalid trusted public key');
  const key = Buffer.from(trustedPublicKeyHex, 'hex');
  const sig = Buffer.from(sigText.toString('utf8').trim(), 'base64');
  const keyId = crypto.createHash('sha256').update(key).digest().subarray(0, 8);
  if (sig.length !== 72 || !crypto.timingSafeEqual(sig.subarray(0, 8), keyId)) {
    throw new Error('Invalid release signature header');
  }
  const publicKey = crypto.createPublicKey({
    key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), key]),
    format: 'der',
    type: 'spki',
  });
  if (!crypto.verify(null, sums, publicKey, sig.subarray(8))) {
    throw new Error('Release signature verification failed');
  }

  const lines = sums.toString('utf8').split(/\r?\n/).filter(Boolean);
  const entries = new Map();
  for (const line of lines) {
    const match = /^([a-fA-F0-9]{64})  ([^\r\n]+)$/.exec(line);
    if (!match || entries.has(match[2])) throw new Error('Invalid or duplicate release checksum entry');
    entries.set(match[2], match[1].toLowerCase());
  }
  const expectedDigest = entries.get(name);
  if (!expectedDigest || expectedDigest !== crypto.createHash('sha256').update(archive).digest('hex')) {
    throw new Error('Release archive checksum mismatch');
  }
}

function pathExists(target) {
  try {
    fs.lstatSync(target);
    return true;
  } catch (error) {
    if (error.code === 'ENOENT') return false;
    throw error;
  }
}

function directoryFiles(target, version) {
  const dirStat = fs.lstatSync(target);
  if (!dirStat.isDirectory() || dirStat.isSymbolicLink()) throw new Error(`Unsafe install directory: ${target}`);
  const names = fs.readdirSync(target).sort();
  if (names.length !== expected.length || names.some((name, i) => name !== [...expected].sort()[i])) {
    throw new Error(`Installed bundle has unexpected or missing files: ${target}`);
  }
  for (const name of expected) {
    const stat = fs.lstatSync(path.join(target, name));
    if (!stat.isFile() || stat.isSymbolicLink()) throw new Error(`Installed bundle contains a non-file: ${name}`);
  }
  if (fs.readFileSync(path.join(target, 'VERSION'), 'utf8').trim() !== version) {
    throw new Error(`Installed bundle version mismatch: ${target}`);
  }
}

function sameBundle(left, right) {
  return expected.every(name => crypto.timingSafeEqual(
    crypto.createHash('sha256').update(fs.readFileSync(path.join(left, name))).digest(),
    crypto.createHash('sha256').update(fs.readFileSync(path.join(right, name))).digest(),
  ));
}

function extractionScript() {
  return `param([string]$ZipPath, [string]$Destination, [string]$RootName)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$expected = @(
  "$RootName/opencode-rs.exe",
  "$RootName/opencode-rs-codemode-bun-worker.exe",
  "$RootName/opencode-rs-bun-fetch-worker.exe",
  "$RootName/LICENSE",
  "$RootName/LICENSE-opencode",
  "$RootName/VERSION"
)
$seen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
$rootSeen = $false
$expanded = [long]0
$zip = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
try {
  if ($zip.Entries.Count -lt $expected.Count -or $zip.Entries.Count -gt ($expected.Count + 1)) {
    throw 'Unexpected ZIP entry count'
  }
  [System.IO.Directory]::CreateDirectory((Join-Path $Destination $RootName)) | Out-Null
  foreach ($entry in $zip.Entries) {
    $attributes = [long]$entry.ExternalAttributes
    $dosAttributes = $attributes -band 0xffff
    $unixType = ($attributes -shr 16) -band 0xf000
    if (($dosAttributes -band 0x400) -ne 0 -or $unixType -eq 0xa000 -or
        ($unixType -ne 0 -and $unixType -ne 0x8000 -and $unixType -ne 0x4000)) {
      throw "ZIP reparse point, link, or special entry rejected: $($entry.FullName)"
    }
    if ($entry.FullName -eq "$RootName/") {
      if ($rootSeen -or $entry.Name -ne '' -or ($unixType -ne 0 -and $unixType -ne 0x4000)) {
        throw 'Invalid root directory entry'
      }
      $rootSeen = $true
      continue
    }
    if ($entry.Name -eq '' -or $expected -cnotcontains $entry.FullName) {
      throw "Unexpected ZIP entry: $($entry.FullName)"
    }
    if (!$seen.Add($entry.FullName)) { throw "Duplicate ZIP entry: $($entry.FullName)" }
    if ($unixType -eq 0x4000) { throw "Directory entry rejected: $($entry.FullName)" }
    if ($entry.Length -gt 1073741824) { throw 'ZIP entry too large' }
    $expanded += $entry.Length
    if ($expanded -gt 2147483648) { throw 'Expanded ZIP too large' }
    $target = Join-Path (Join-Path $Destination $RootName) $entry.Name
    $inputStream = $entry.Open()
    try {
      $outputStream = [System.IO.File]::Open($target, [System.IO.FileMode]::CreateNew,
        [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
      try { $inputStream.CopyTo($outputStream) }
      finally { $outputStream.Dispose() }
    } finally { $inputStream.Dispose() }
  }
  if ($seen.Count -ne $expected.Count) { throw 'ZIP is missing required files' }
} finally { $zip.Dispose() }
`;
}

async function install(version, destination, options = {}) {
  if (!/^\d+\.\d+\.\d+-rs\.\d+(?:-[a-zA-Z0-9.-]+)?$/.test(version)) throw new Error('Invalid version');
  const tag = `v${version}`;
  const root = `opencode-rs-${tag}-windows-x64`;
  const name = `${root}.zip`;
  const base = `https://github.com/${repo}/releases/download/${tag}/`;
  const downloadAsset = options.downloadAsset || download;
  const trustedPublicKeyHex = options.trustedPublicKeyHex || pubHex;
  const powershellPath = options.powershellPath || 'powershell.exe';
  fs.mkdirSync(destination, {recursive: true});
  const destinationStat = fs.lstatSync(destination);
  if (!destinationStat.isDirectory() || destinationStat.isSymbolicLink()) {
    throw new Error(`Unsafe install destination: ${destination}`);
  }

  const [archive, sums, sig] = await Promise.all([
    downloadAsset(base + name),
    downloadAsset(base + 'SHA256SUMS'),
    downloadAsset(base + 'SHA256SUMS.sig'),
  ]);
  verify(sums, sig, archive, name, trustedPublicKeyHex);

  const staging = fs.mkdtempSync(path.join(destination, '.windows-stage-'));
  try {
    const zip = path.join(staging, name);
    fs.writeFileSync(zip, archive, {flag: 'wx'});
    const script = path.join(staging, 'extract-release.ps1');
    fs.writeFileSync(script, extractionScript(), {flag: 'wx'});
    const command = spawnSync(
      powershellPath,
      ['-NoProfile', '-NonInteractive', '-File', script, zip, staging, root],
      {stdio: 'pipe', encoding: 'utf8', timeout: 300000},
    );
    if (command.error || command.status !== 0) {
      throw new Error(`Safe ZIP extraction failed: ${command.stderr || command.error?.message || `exit ${command.status}`}`);
    }
    const extracted = path.join(staging, root);
    directoryFiles(extracted, version);

    const target = path.join(destination, tag);
    if (pathExists(target)) {
      directoryFiles(target, version);
      if (!sameBundle(target, extracted)) throw new Error(`Existing version directory differs from signed release: ${target}`);
    } else {
      fs.renameSync(extracted, target);
      directoryFiles(target, version);
    }

    const current = path.join(destination, 'current');
    const backup = path.join(destination, '.opencode-rs-previous-current');
    if (pathExists(backup)) {
      if (pathExists(current)) {
        const currentVersion = fs.readFileSync(path.join(current, 'VERSION'), 'utf8').trim();
        const backupVersion = fs.readFileSync(path.join(backup, 'VERSION'), 'utf8').trim();
        directoryFiles(current, currentVersion);
        directoryFiles(backup, backupVersion);
        fs.rmSync(backup, {recursive: true});
      } else {
        const backupVersion = fs.readFileSync(path.join(backup, 'VERSION'), 'utf8').trim();
        directoryFiles(backup, backupVersion);
        fs.renameSync(backup, current);
      }
    }
    if (pathExists(current)) {
      const currentVersion = fs.readFileSync(path.join(current, 'VERSION'), 'utf8').trim();
      directoryFiles(current, currentVersion);
    }

    const replacement = path.join(staging, 'verified-current');
    fs.cpSync(target, replacement, {recursive: true, errorOnExist: true, force: false});
    directoryFiles(replacement, version);
    let movedCurrent = false;
    if (pathExists(current)) {
      fs.renameSync(current, backup);
      movedCurrent = true;
    }
    try {
      fs.renameSync(replacement, current);
    } catch (error) {
      if (movedCurrent && !pathExists(current)) fs.renameSync(backup, current);
      throw error;
    }
    if (movedCurrent) {
      try {
        fs.rmSync(backup, {recursive: true});
      } catch (error) {
        console.error(`Warning: new version installed but previous bundle cleanup failed: ${error.message}`);
      }
    }
  } finally {
    fs.rmSync(staging, {recursive: true, force: true});
  }
}

if (require.main === module) {
  const version = process.argv[2];
  const destination = process.argv[3];
  if (!version || !destination) {
    console.error('Usage: install-windows.js <version> <destination>');
    process.exit(2);
  }
  install(version, destination).catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}

module.exports = {verify, install};
