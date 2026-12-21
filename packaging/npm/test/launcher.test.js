'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const launcher = path.join(__dirname, '..', 'bin', 'opencode-rs.js');
const nativeDir = path.join(__dirname, '..', 'native');
test('npm launcher runs verified bundle and propagates manager marker', {skip: process.platform === 'win32' ? 'Unix shell fixture is not a Windows executable' : false}, () => {
 const home = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-rs-launcher-'));
 try {
  const binary = path.join(nativeDir, 'current/opencode-rs');
  fs.mkdirSync(path.dirname(binary), {recursive:true});
  fs.writeFileSync(binary, '#!/bin/sh\nprintf "%s\\n" "$OPENCODE_RS_PACKAGE_MANAGER"\n', {mode:0o755});
  for (const expected of ['npm','bun']) {
   fs.writeFileSync(path.join(nativeDir, 'package-manager.json'), JSON.stringify({manager:expected}));
   const result = spawnSync(process.execPath, [launcher], {env:{...process.env,HOME:home},encoding:'utf8'});
   assert.equal(result.status,0,result.stderr);
   assert.equal(result.stdout.trim(),expected);
  }
 } finally {fs.rmSync(nativeDir,{recursive:true,force:true});fs.rmSync(home,{recursive:true,force:true});}
});
test('missing native bundle fails without installing anything',()=>{
 fs.rmSync(nativeDir,{recursive:true,force:true});
 const home=fs.mkdtempSync(path.join(os.tmpdir(),'opencode-rs-missing-'));
 try {const r=spawnSync(process.execPath,[launcher],{env:{...process.env,HOME:home},encoding:'utf8'});assert.notEqual(r.status,0);assert.match(r.stderr,/not installed/);}finally{fs.rmSync(home,{recursive:true,force:true});}
});

test('Windows launcher executes the .exe bundle', {skip: process.platform !== 'win32'}, () => {
 const home = fs.mkdtempSync(path.join(os.tmpdir(), 'opencode-rs-win-launcher-'));
 try {
  const binary = path.join(nativeDir, 'current', 'opencode-rs.exe');
  fs.mkdirSync(path.dirname(binary), {recursive:true});
  fs.copyFileSync(process.execPath, binary);
  const result = spawnSync(process.execPath, [launcher, '--version'], {encoding:'utf8'});
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /v\d+\./);
 } finally {
  fs.rmSync(nativeDir, {recursive:true, force:true});
  fs.rmSync(home, {recursive:true, force:true});
 }
});
