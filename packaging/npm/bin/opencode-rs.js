#!/usr/bin/env node
// Local binary launcher. Package publishing requires a signed-archive installer.
const { spawnSync } = require('node:child_process');
const { homedir } = require('node:os');
const { join } = require('node:path');
const binary = join(homedir(), '.local', 'share', 'opencode-rust', 'current', process.platform === 'win32' ? 'opencode-rs.exe' : 'opencode-rs');
const result = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' });
if (result.error) {
  console.error('OpenCode Rust binary is not installed. Use the verified release installer first.');
  process.exit(1);
}
process.exit(result.status ?? 1);
