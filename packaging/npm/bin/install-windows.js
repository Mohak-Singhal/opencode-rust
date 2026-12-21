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
const expected = ['opencode-rs.exe','opencode-rs-codemode-bun-worker.exe','opencode-rs-bun-fetch-worker.exe','LICENSE','LICENSE-opencode','VERSION'];
async function download(url) {
  const response = await fetch(url, {signal: AbortSignal.timeout(300000)});
  if (!response.ok) throw new Error(`Download failed (${response.status}): ${url}`);
  const length = Number(response.headers.get('content-length') || 0);
  if (length > 1024*1024*1024) throw new Error('Release asset too large');
  const chunks = []; let total = 0;
  for await (const chunk of response.body) {
    total += chunk.length;
    if (total > 1024*1024*1024) throw new Error('Release asset too large');
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}
function verify(sums, sigText, archive, name) {
  const key = Buffer.from(pubHex,'hex');
  const sig = Buffer.from(sigText.toString('utf8').trim(),'base64');
  if (sig.length !== 72 || !crypto.timingSafeEqual(sig.subarray(0,8),crypto.createHash('sha256').update(key).digest().subarray(0,8))) throw new Error('Invalid release signature header');
  const publicKey = crypto.createPublicKey({key:Buffer.concat([Buffer.from('302a300506032b6570032100','hex'),key]),format:'der',type:'spki'});
  if (!crypto.verify(null,sums,publicKey,sig.subarray(8))) throw new Error('Release signature verification failed');
  const lines = sums.toString('utf8').split(/\r?\n/).filter(Boolean);
  const matches = lines.map(line => /^([a-fA-F0-9]{64})  (.+)$/.exec(line)).filter(Boolean).filter(m => m[2] === name);
  if (matches.length !== 1 || matches[0][1].toLowerCase() !== crypto.createHash('sha256').update(archive).digest('hex')) throw new Error('Release archive checksum mismatch');
}
async function install(version, destination) {
  if (!/^\d+\.\d+\.\d+-rs\.\d+(?:-[a-zA-Z0-9.-]+)?$/.test(version)) throw new Error('Invalid version');
  const tag = `v${version}`, root = `opencode-rs-${tag}-windows-x64`, name = `${root}.zip`;
  const base = `https://github.com/${repo}/releases/download/${tag}/`;
  const [archive,sums,sig] = await Promise.all([download(base+name),download(base+'SHA256SUMS'),download(base+'SHA256SUMS.sig')]);
  verify(sums,sig,archive,name);
  const staging = fs.mkdtempSync(path.join(destination,'.windows-stage-'));
  try {
    const zip = path.join(staging,name);
    fs.writeFileSync(zip,archive);
    const script = `Add-Type -AssemblyName System.IO.Compression.FileSystem; $z=[IO.Compression.ZipFile]::OpenRead($args[0]); try { $names=@($z.Entries | Where-Object { $_.Name -ne '' } | ForEach-Object { $_.FullName }); $required=@(${expected.map(n=>`'${root}/${n}'`).join(',')}); if($names.Count -ne $required.Count) { throw 'Unexpected ZIP entry count' }; foreach($n in $names) { if($required -cnotcontains $n) { throw "Unexpected ZIP entry: $n" } }; [IO.Compression.ZipFile]::ExtractToDirectory($args[0],$args[1]) } finally { $z.Dispose() }`;
    const command = spawnSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',script,zip,staging],{stdio:'pipe',encoding:'utf8'});
    if (command.error || command.status !== 0) throw new Error(`Safe ZIP extraction failed: ${command.stderr || command.error?.message}`);
    const extracted = path.join(staging,root);
    for(const file of expected) if(!fs.statSync(path.join(extracted,file)).isFile()) throw new Error(`Missing ${file}`);
    if(fs.readFileSync(path.join(extracted,'VERSION'),'utf8').trim() !== version) throw new Error('VERSION mismatch');
    const target = path.join(destination,tag);
    if(!fs.existsSync(target)) fs.renameSync(extracted,target);
    const current = path.join(destination,'current');
    const replacement = path.join(staging,'verified-current');
    fs.cpSync(target,replacement,{recursive:true,errorOnExist:true,force:false});
    const backup = path.join(destination,'.previous-current');
    if(fs.existsSync(backup)) fs.rmSync(backup,{recursive:true,force:true});
    if(fs.existsSync(current)) fs.renameSync(current,backup);
    try { fs.renameSync(replacement,current); } catch (error) {
      if(fs.existsSync(backup) && !fs.existsSync(current)) fs.renameSync(backup,current);
      throw error;
    }
    if(fs.existsSync(backup)) fs.rmSync(backup,{recursive:true,force:true});
  } finally {fs.rmSync(staging,{recursive:true,force:true});}
}
if(require.main === module) {
  const version=process.argv[2], dest=process.argv[3];
  if(!version || !dest) { console.error('Usage: install-windows.js <version> <destination>'); process.exit(2); }
  fs.mkdirSync(dest,{recursive:true});
  install(version,dest).catch(error=>{console.error(error.message);process.exitCode=1;});
}
module.exports={verify,install};
