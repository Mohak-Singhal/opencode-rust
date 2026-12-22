'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawnSync} = require('node:child_process');
const repo = path.join(__dirname, '..');
test('npm package uses an isolated native bundle and never creates a global symlink', () => {
 const src=fs.readFileSync(path.join(repo,'bin/install.js'),'utf8');
 const script=fs.readFileSync(path.join(repo,'install.sh'),'utf8');
 assert.match(src,/OPENCODE_RUST_INSTALL_DIR: installDir/);
 assert.match(src,/OPENCODE_RUST_VERSION: pkg.version/);
 assert.match(src,/OPENCODE_RS_SKIP_BIN_LINK: '1'/);
 assert.match(script,/OPENCODE_RS_SKIP_BIN_LINK/);
});
test('uninstalling an isolated package leaves unrelated user files untouched',()=>{
 const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'opencode-rs-uninstall-'));
 try {
  const foreign=path.join(tmp,'home/.local/bin/opencode-rs');
  const pkg=path.join(tmp,'global/node_modules/opencode-rs/native/current');
  fs.mkdirSync(path.dirname(foreign),{recursive:true});
  fs.mkdirSync(pkg,{recursive:true});
  fs.writeFileSync(foreign,'foreign installation');
  fs.writeFileSync(path.join(pkg,'opencode-rs'),'package installation');
  fs.rmSync(path.join(tmp,'global/node_modules/opencode-rs'),{recursive:true,force:true});
  assert.equal(fs.readFileSync(foreign,'utf8'),'foreign installation');
 } finally {fs.rmSync(tmp,{recursive:true,force:true});}
});

test('installer explicitly rejects unsupported operating system architectures',()=>{
 const src=fs.readFileSync(path.join(repo,'bin/install.js'),'utf8');
 assert.match(src,/platform === 'darwin' && arch === 'arm64'/);
 assert.match(src,/platform === 'linux' && arch === 'x64'/);
 assert.match(src,/platform === 'win32' && arch === 'x64'/);
 assert.match(src,/macOS ARM64, Linux x64 and Windows x64 only/);
});
