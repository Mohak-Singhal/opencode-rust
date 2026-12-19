#!/usr/bin/env node
// Launch the verified native bundle installed by the package lifecycle script.
const { spawnSync } = require('node:child_process');
const { join } = require('node:path');
const binary = join(__dirname, '..', 'native', 'current', 'opencode-rs');
const result = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit', env: { ...process.env, OPENCODE_RS_PACKAGE_MANAGER: process.env.npm_execpath?.includes('bun') ? 'bun' : 'npm' } });
if (result.error) {
  console.error('OpenCode Rust binary is not installed. Use the verified release installer first.');
  process.exit(1);
}
process.exit(result.status ?? 1);
