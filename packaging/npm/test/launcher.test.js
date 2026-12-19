'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const launcher = path.join(__dirname, '..', 'bin', 'opencode-rs.js');
test('npm launcher runs verified bundle and propagates manager marker', () => {
 const home = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-rs-launcher-'));
 try {
  const binary = path.join(home, '.local/share/opencode-rust/current/opencode-rs');
  fs.mkdirSync(path.dirname(binary), {recursive:true});
  fs.writeFileSync(binary, '#!/bin/sh\nprintf "%s\\n" "$OPENCODE_RS_PACKAGE_MANAGER"\n', {mode:0o755});
  for (const [exec, expected] of [['/usr/bin/npm','npm'],['/usr/bin/bun','bun']]) {
   const result = spawnSync(process.execPath, [launcher], {env:{...process.env,HOME:home,npm_execpath:exec},encoding:'utf8'});
   assert.equal(result.status,0,result.stderr);
   assert.equal(result.stdout.trim(),expected);
  }
 } finally {fs.rmSync(home,{recursive:true,force:true});}
});
test('missing native bundle fails without installing anything',()=>{
 const home=fs.mkdtempSync(path.join(os.tmpdir(),'opencode-rs-missing-'));
 try {const r=spawnSync(process.execPath,[launcher],{env:{...process.env,HOME:home},encoding:'utf8'});assert.notEqual(r.status,0);assert.match(r.stderr,/not installed/);}finally{fs.rmSync(home,{recursive:true,force:true});}
});
