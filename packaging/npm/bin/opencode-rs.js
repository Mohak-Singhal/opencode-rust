#!/usr/bin/env node
// Launch the verified native bundle installed by the package lifecycle script.
const { spawnSync } = require('node:child_process');
const { join } = require('node:path');
const { readFileSync } = require('node:fs');
const executable = process.platform === 'win32' ? 'opencode-rs.exe' : 'opencode-rs';
const binary = join(__dirname, '..', 'native', 'current', executable);
let manager = 'npm';
try {
  const saved = JSON.parse(readFileSync(join(__dirname, '..', 'native', 'package-manager.json'), 'utf8'));
  if (saved.manager === 'npm' || saved.manager === 'bun') manager = saved.manager;
} catch {
  // Older packages did not record the installer. npm is the safe default.
}
const result = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit', env: { ...process.env, OPENCODE_RS_PACKAGE_MANAGER: manager } });
if (result.error) {
  console.error('OpenCode Rust binary is not installed. Use the verified release installer first.');
  process.exit(1);
}
process.exit(result.status ?? 1);
