#!/usr/bin/env node
'use strict';
const { spawnSync } = require('node:child_process');
const { join } = require('node:path');
const { arch, platform } = require('node:process');
const { accessSync, constants, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } = require('node:fs');
const { detectCurrentManager } = require('./preinstall');

const installer = join(__dirname, '..', platform === 'win32' ? 'bin/install-windows.js' : 'install.sh');
if (!existsSync(installer)) {
  console.error('OpenCode Rust installer is missing from the package.');
  process.exit(1);
}
if (!((platform === 'darwin' && arch === 'arm64') || (platform === 'linux' && arch === 'x64') || (platform === 'win32' && arch === 'x64'))) {
  console.error('OpenCode Rust supports macOS ARM64, Linux x64 and Windows x64 only.');
  process.exit(1);
}

const pkg = JSON.parse(readFileSync(join(__dirname, '..', 'package.json'), 'utf8'));
const installDir = join(__dirname, '..', 'native');
const hadCurrent = existsSync(join(installDir, 'current'));
mkdirSync(installDir, { recursive: true });

const result = spawnSync(
  platform === 'win32' ? process.execPath : 'bash',
  platform === 'win32' ? [installer, pkg.version, installDir] : [installer],
  {
    stdio: 'inherit',
    env: {
      ...process.env,
      OPENCODE_RS_SKIP_BIN_LINK: '1',
      OPENCODE_RUST_INSTALL_DIR: installDir,
      OPENCODE_RUST_VERSION: pkg.version,
    },
  }
);

function rollbackOnFailure() {
  if (!hadCurrent && !existsSync(join(installDir, 'current'))) {
    try {
      rmSync(installDir, { recursive: true, force: true });
    } catch {
      // Best-effort cleanup of empty/partial staging directory.
    }
  }
}

if (result.error) {
  rollbackOnFailure();
  console.error(`Could not launch verified installer: ${result.error.message}`);
  process.exit(1);
}

if (result.status !== 0) {
  rollbackOnFailure();
  process.exit(result.status ?? 1);
}

const ext = platform === 'win32' ? '.exe' : '';
const requiredBins = [
  `opencode-rs${ext}`,
  `opencode-rs-codemode-bun-worker${ext}`,
  `opencode-rs-bun-fetch-worker${ext}`,
];
for (const binName of requiredBins) {
  const binPath = join(installDir, 'current', binName);
  try {
    accessSync(binPath, platform === 'win32' ? constants.F_OK : constants.X_OK);
  } catch {
    rollbackOnFailure();
    console.error(`Verified native bundle is incomplete: missing executable ${binName}`);
    process.exit(1);
  }
}

const manager = detectCurrentManager(process.env, __dirname);
try {
  writeFileSync(join(installDir, 'package-manager.json'), JSON.stringify({ manager }) + '\n');
} catch (error) {
  // The native bundle is installed; the marker only records ownership for
  // the updater. Warn instead of failing an otherwise successful install.
  console.error(`Warning: could not record package-manager ownership: ${error.message}`);
}
process.exit(0);
