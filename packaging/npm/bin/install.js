#!/usr/bin/env node
'use strict';
const { spawnSync } = require('node:child_process');
const { join } = require('node:path');
const { arch, platform } = require('node:process');
const { existsSync, mkdirSync, readFileSync, writeFileSync } = require('node:fs');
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
mkdirSync(installDir, { recursive: true });
const result = spawnSync(platform === 'win32' ? process.execPath : 'bash', platform === 'win32' ? [installer, pkg.version, installDir] : [installer], { stdio: 'inherit', env: { ...process.env, OPENCODE_RS_SKIP_BIN_LINK: '1', OPENCODE_RUST_INSTALL_DIR: installDir, OPENCODE_RUST_VERSION: pkg.version } });
if (result.status === 0) {
  const manager = process.env.npm_execpath?.toLowerCase().includes('bun') ? 'bun' : 'npm';
  try {
    writeFileSync(join(installDir, 'package-manager.json'), JSON.stringify({ manager }) + '\n');
  } catch (error) {
    // The native bundle is installed; the marker only records ownership for
    // the updater. Warn instead of failing an otherwise successful install.
    console.error(`Warning: could not record package-manager ownership: ${error.message}`);
  }
}
if (result.error) console.error(`Could not launch verified installer: ${result.error.message}`);
process.exit(result.status ?? 1);
