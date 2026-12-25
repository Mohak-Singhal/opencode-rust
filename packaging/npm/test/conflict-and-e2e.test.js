'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const http = require('node:http');
const { execFileSync, spawn, spawnSync } = require('node:child_process');

function runAsync(cmd, args, options = {}) {
  return new Promise((resolve) => {
    const child = spawn(cmd, args, { ...options, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (c) => { stdout += c; });
    child.stderr.on('data', (c) => { stderr += c; });
    child.on('close', (status) => resolve({ status, stdout, stderr }));
    child.on('error', (error) => resolve({ status: 1, stdout, stderr: String(error) }));
  });
}
const { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { checkGlobalConflict, detectCurrentManager } = require('../bin/preinstall');

const PKG_DIR = join(__dirname, '..');

function makeSignedReleaseFixture(workDir, version, platformName) {
  const tag = `v${version}`;
  const rootName = `opencode-rs-${tag}-${platformName}`;
  const stageDir = join(workDir, 'fixture-stage', rootName);
  mkdirSync(stageDir, { recursive: true });
  writeFileSync(
    join(stageDir, 'opencode-rs'),
    `#!/bin/sh\necho "opencode-rs ${version} (pm=\${OPENCODE_RS_PACKAGE_MANAGER:-unset})"\n`
  );
  writeFileSync(join(stageDir, 'opencode-rs-codemode-bun-worker'), '#!/bin/sh\necho codemode-ok\n');
  writeFileSync(join(stageDir, 'opencode-rs-bun-fetch-worker'), '#!/bin/sh\necho fetch-ok\n');
  writeFileSync(join(stageDir, 'LICENSE'), 'MIT\n');
  writeFileSync(join(stageDir, 'LICENSE-opencode'), 'MIT\n');
  writeFileSync(join(stageDir, 'VERSION'), `${version}\n`);
  for (const bin of ['opencode-rs', 'opencode-rs-codemode-bun-worker', 'opencode-rs-bun-fetch-worker']) {
    chmodSync(join(stageDir, bin), 0o755);
  }
  const archiveName = `${rootName}.tar.gz`;
  const assetsDir = join(workDir, 'assets', tag);
  mkdirSync(assetsDir, { recursive: true });
  execFileSync('tar', ['-czf', join(assetsDir, archiveName), '-C', join(workDir, 'fixture-stage'), rootName], {
    env: { ...process.env, COPYFILE_DISABLE: '1' },
  });

  const archiveBytes = readFileSync(join(assetsDir, archiveName));
  const archiveSha = crypto.createHash('sha256').update(archiveBytes).digest('hex');
  const sumsText = `${archiveSha}  ${archiveName}\n`;
  writeFileSync(join(assetsDir, 'SHA256SUMS'), sumsText);

  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const spki = publicKey.export({ format: 'der', type: 'spki' });
  const pubRaw = spki.subarray(-32);
  const pubHex = pubRaw.toString('hex');
  const keyId = crypto.createHash('sha256').update(pubRaw).digest().subarray(0, 8);
  const sigRaw = crypto.sign(null, Buffer.from(sumsText), privateKey);
  writeFileSync(join(assetsDir, 'SHA256SUMS.sig'), Buffer.concat([keyId, sigRaw]).toString('base64') + '\n');

  return { assetsDir, tag, archiveName, pubHex };
}

function startStaticServer(rootDir) {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const rel = (req.url || '/').replace(/^\/+/, '');
      const filePath = join(rootDir, rel);
      if (!existsSync(filePath)) {
        res.statusCode = 404;
        res.end('not found');
        return;
      }
      res.statusCode = 200;
      res.end(readFileSync(filePath));
    });
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      resolve({ server, baseUrl: `http://127.0.0.1:${addr.port}` });
    });
  });
}

function makeTestPackageCopy(workDir, pubHex) {
  const pkgCopy = join(workDir, 'pkg');
  cpSync(PKG_DIR, pkgCopy, {
    recursive: true,
    filter: (src) => !src.includes(`${join(PKG_DIR, 'native')}`) && !src.includes('node_modules'),
  });
  const installerPath = join(pkgCopy, 'install.sh');
  const original = readFileSync(installerPath, 'utf8');
  const patched = original.replace(/trusted_key='[0-9a-fA-F]{64}'/, `trusted_key='${pubHex}'`);
  writeFileSync(installerPath, patched);
  chmodSync(installerPath, 0o755);
  return pkgCopy;
}

test('preinstall detects Homebrew ownership conflict and gives safe switching guidance', () => {
  const dir = mkdtempSync(join(tmpdir(), 'oc-conflict-brew-'));
  try {
    const exeName = process.platform === 'win32' ? 'opencode-rs.cmd' : 'opencode-rs';
    const cellarBin = join(dir, 'opt', 'homebrew', 'Cellar', 'opencode-rs', '2.6.3-rs.2', 'bin', exeName);
    mkdirSync(join(dir, 'opt', 'homebrew', 'Cellar', 'opencode-rs', '2.6.3-rs.2', 'bin'), { recursive: true });
    writeFileSync(cellarBin, '#!/bin/sh\necho brew\n');
    const globalBin = join(dir, 'global-bin');
    mkdirSync(globalBin, { recursive: true });
    symlinkSync(cellarBin, join(globalBin, exeName));

    const res = checkGlobalConflict({
      npm_config_global: 'true',
      OPENCODE_RS_TEST_GLOBAL_BIN: globalBin,
      npm_config_user_agent: 'npm/11.0.0 node/v22.0.0 darwin arm64',
    });
    assert.equal(res.conflict, true);
    assert.equal(res.owner, 'homebrew');
    assert.match(res.guidance, /brew upgrade opencode-rs/);
    assert.match(res.guidance, /brew uninstall opencode-rs/);
    assert.match(res.guidance, /Never use --force/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('preinstall allows same-manager reinstall and blocks cross-manager overwrite', () => {
  const dir = mkdtempSync(join(tmpdir(), 'oc-conflict-pm-'));
  try {
    const exeName = process.platform === 'win32' ? 'opencode-rs.cmd' : 'opencode-rs';
    const npmTarget = join(dir, 'lib', 'node_modules', 'opencode-rs', 'bin', 'opencode-rs.js');
    mkdirSync(join(dir, 'lib', 'node_modules', 'opencode-rs', 'bin'), { recursive: true });
    writeFileSync(npmTarget, '#!/usr/bin/env node\n');
    const globalBin = join(dir, 'bin');
    mkdirSync(globalBin, { recursive: true });
    symlinkSync(npmTarget, join(globalBin, exeName));

    const samePm = checkGlobalConflict({
      npm_config_global: 'true',
      OPENCODE_RS_TEST_GLOBAL_BIN: globalBin,
      npm_config_user_agent: 'npm/11.0.0',
    });
    assert.equal(samePm.conflict, false);

    const crossPm = checkGlobalConflict({
      npm_config_global: 'true',
      OPENCODE_RS_TEST_GLOBAL_BIN: globalBin,
      npm_config_user_agent: 'bun/1.4.4',
    });
    assert.equal(crossPm.conflict, true);
    assert.equal(crossPm.owner, 'npm');
    assert.match(crossPm.guidance, /npm uninstall -g opencode-rs/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('detectCurrentManager identifies Bun via user-agent and execpath', () => {
  assert.equal(detectCurrentManager({ npm_config_user_agent: 'bun/1.4.4 darwin arm64' }), 'bun');
  assert.equal(detectCurrentManager({ npm_execpath: '/opt/homebrew/bin/bun' }), 'bun');
  assert.equal(detectCurrentManager({ npm_config_user_agent: 'npm/11.20.0 node/v26.0.0' }), 'npm');
});

test('isolated npm install -g installs signed bundle, workers, launches CLI, rolls back on failure, and uninstalls cleanly', {
  skip: process.platform === 'win32',
}, async () => {
  const plat = process.platform === 'darwin' && process.arch === 'arm64'
    ? 'darwin-arm64'
    : process.platform === 'linux' && process.arch === 'x64'
      ? 'linux-x64'
      : null;
  if (!plat) return;

  const work = mkdtempSync(join(tmpdir(), 'oc-npm-e2e-'));
  let server;
  try {
    const pkg = JSON.parse(readFileSync(join(PKG_DIR, 'package.json'), 'utf8'));
    const fixture = makeSignedReleaseFixture(work, pkg.version, plat);
    const pkgCopy = makeTestPackageCopy(work, fixture.pubHex);
    const packDir = join(work, 'pack');
    mkdirSync(packDir, { recursive: true });
    execFileSync('npm', ['pack', pkgCopy, '--pack-destination', packDir], { stdio: 'pipe' });
    const tgz = join(packDir, `opencode-rs-${pkg.version}.tgz`);
    const srv = await startStaticServer(join(work, 'assets'));
    server = srv.server;

    const prefix = join(work, 'npm-prefix');
    mkdirSync(prefix, { recursive: true });
    const env = {
      ...process.env,
      npm_config_prefix: prefix,
      npm_config_cache: join(work, 'npm-cache'),
      OPENCODE_RUST_BASE_URL: srv.baseUrl,
    };

    // 1. Clean global npm install
    const inst = await runAsync('npm', ['install', '-g', '--no-audit', '--no-fund', tgz], { env });
    assert.equal(inst.status, 0, `npm install failed:\n${inst.stdout}\n${inst.stderr}`);

    const globalBin = join(prefix, 'bin', 'opencode-rs');
    assert.ok(existsSync(globalBin), 'global opencode-rs launcher missing');

    // 2. Launch CLI via global launcher
    const run = await runAsync(globalBin, ['--version'], { env });
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, new RegExp(`opencode-rs ${pkg.version.replace(/\./g, '\\.')} \\(pm=npm\\)`));

    // 3. Verify workers and manager ownership marker
    const nativeCurrent = join(prefix, 'lib', 'node_modules', 'opencode-rs', 'native', 'current');
    assert.ok(existsSync(join(nativeCurrent, 'opencode-rs-codemode-bun-worker')));
    assert.ok(existsSync(join(nativeCurrent, 'opencode-rs-bun-fetch-worker')));
    const marker = JSON.parse(
      readFileSync(join(prefix, 'lib', 'node_modules', 'opencode-rs', 'native', 'package-manager.json'), 'utf8')
    );
    assert.equal(marker.manager, 'npm');

    // 4. Reinstall (same PM) succeeds cleanly
    const reinst = await runAsync('npm', ['install', '-g', '--no-audit', '--no-fund', tgz], { env });
    assert.equal(reinst.status, 0, `npm reinstall failed:\n${reinst.stderr}`);

    // 5. Uninstall removes cleanly
    const uninst = await runAsync('npm', ['uninstall', '-g', 'opencode-rs'], { env });
    assert.equal(uninst.status, 0, uninst.stderr);
    assert.equal(existsSync(globalBin), false);

    // 6. Offline / failed download rolls back cleanly
    const failed = await runAsync('npm', ['install', '-g', '--no-audit', '--no-fund', tgz], {
      env: { ...env, OPENCODE_RUST_BASE_URL: 'http://127.0.0.1:1/unreachable' },
    });
    assert.notEqual(failed.status, 0);
    assert.equal(existsSync(globalBin), false);
  } finally {
    if (server) server.close();
    rmSync(work, { recursive: true, force: true });
  }
});

test('isolated bun install -g installs signed bundle, records bun ownership, launches CLI, and removes cleanly', {
  skip: process.platform === 'win32' || spawnSync('bun', ['--version']).status !== 0,
}, async () => {
  const plat = process.platform === 'darwin' && process.arch === 'arm64'
    ? 'darwin-arm64'
    : process.platform === 'linux' && process.arch === 'x64'
      ? 'linux-x64'
      : null;
  if (!plat) return;

  const work = mkdtempSync(join(tmpdir(), 'oc-bun-e2e-'));
  let server;
  try {
    const pkg = JSON.parse(readFileSync(join(PKG_DIR, 'package.json'), 'utf8'));
    const fixture = makeSignedReleaseFixture(work, pkg.version, plat);
    const pkgCopy = makeTestPackageCopy(work, fixture.pubHex);
    const packDir = join(work, 'pack');
    mkdirSync(packDir, { recursive: true });
    execFileSync('npm', ['pack', pkgCopy, '--pack-destination', packDir], { stdio: 'pipe' });
    const tgz = join(packDir, `opencode-rs-${pkg.version}.tgz`);
    const srv = await startStaticServer(join(work, 'assets'));
    server = srv.server;

    const bunInstall = join(work, 'bun-home');
    mkdirSync(join(bunInstall, 'bin'), { recursive: true });
    const env = {
      ...process.env,
      BUN_INSTALL: bunInstall,
      OPENCODE_RUST_BASE_URL: srv.baseUrl,
    };

    // 1. Clean global Bun install (trust lifecycle script for local tarball)
    const inst = await runAsync('bun', ['add', '-g', '--trust', tgz], { env });
    assert.equal(inst.status, 0, `bun add -g failed:\n${inst.stdout}\n${inst.stderr}`);

    const bunBin = join(bunInstall, 'bin', 'opencode-rs');
    assert.ok(existsSync(bunBin), 'global bun opencode-rs launcher missing');

    // 2. Launch CLI via Bun global launcher & verify bun ownership
    const run = await runAsync(bunBin, ['--version'], { env });
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, new RegExp(`opencode-rs ${pkg.version.replace(/\./g, '\\.')} \\(pm=bun\\)`));

    // 3. Reinstall via Bun succeeds
    const reinst = await runAsync('bun', ['add', '-g', '--trust', tgz], { env });
    assert.equal(reinst.status, 0, reinst.stderr);

    // 4. Remove cleanly
    const rmRes = await runAsync('bun', ['remove', '-g', 'opencode-rs'], { env });
    assert.equal(rmRes.status, 0, rmRes.stderr);
    assert.equal(existsSync(bunBin), false);

    // 5. Failed Bun install rolls back cleanly
    const failed = await runAsync('bun', ['add', '-g', '--trust', tgz], {
      env: { ...env, OPENCODE_RUST_BASE_URL: 'http://127.0.0.1:1/unreachable' },
    });
    assert.notEqual(failed.status, 0);
    assert.equal(existsSync(bunBin), false);
  } finally {
    if (server) server.close();
    rmSync(work, { recursive: true, force: true });
  }
});
