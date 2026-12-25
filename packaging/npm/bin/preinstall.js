#!/usr/bin/env node
'use strict';
const { existsSync, lstatSync, readlinkSync } = require('node:fs');
const { dirname, join, resolve } = require('node:path');

function detectCurrentManager(env = process.env, pkgDir = __dirname) {
  const execPath = (env.npm_execpath || '').toLowerCase();
  const ua = (env.npm_config_user_agent || '').toLowerCase();
  const normDir = String(pkgDir || '').replace(/\\/g, '/');
  const bunInstall = (env.BUN_INSTALL || '').replace(/\\/g, '/').replace(/\/+$/, '');
  if (
    process.versions?.bun ||
    execPath.includes('bun') ||
    ua.startsWith('bun/') ||
    normDir.includes('/.bun/') ||
    normDir.includes('/install/global/node_modules/') ||
    (bunInstall && normDir.startsWith(`${bunInstall}/`))
  ) {
    return 'bun';
  }
  if (execPath.includes('pnpm') || ua.startsWith('pnpm/')) return 'pnpm';
  if (execPath.includes('yarn') || ua.startsWith('yarn/')) return 'yarn';
  return 'npm';
}

function resolveGlobalBinDir(env = process.env, manager = detectCurrentManager(env)) {
  if (env.OPENCODE_RS_TEST_GLOBAL_BIN) return env.OPENCODE_RS_TEST_GLOBAL_BIN;
  if (manager === 'bun') {
    const bunInstall = env.BUN_INSTALL || (env.HOME ? join(env.HOME, '.bun') : '');
    return bunInstall ? join(bunInstall, 'bin') : null;
  }
  const prefix = env.npm_config_prefix || env.PREFIX || '';
  if (prefix) {
    return process.platform === 'win32' ? prefix : join(prefix, 'bin');
  }
  // Fallback: Node's own bin directory when prefix is not explicitly exported.
  return process.execPath ? dirname(process.execPath) : null;
}

function classifyExistingBinary(binPath) {
  let target = binPath;
  try {
    const stat = lstatSync(binPath);
    if (stat.isSymbolicLink()) {
      const raw = readlinkSync(binPath);
      target = resolve(dirname(binPath), raw);
    }
  } catch {
    return null;
  }
  const normalized = target.replace(/\\/g, '/');
  if (normalized.includes('/Cellar/opencode-rs/') || normalized.includes('/opt/homebrew/Cellar/')) {
    return { owner: 'homebrew', target };
  }
  if (normalized.includes('/.local/share/opencode-rust/')) {
    return { owner: 'standalone', target };
  }
  if (normalized.includes('/.bun/') || normalized.includes('/bun/install/global/')) {
    return { owner: 'bun', target };
  }
  if (normalized.includes('/node_modules/opencode-rs/')) {
    return { owner: 'npm', target };
  }
  return { owner: 'other', target };
}

function checkGlobalConflict(env = process.env) {
  const isGlobal =
    env.npm_config_global === 'true' ||
    env.OPENCODE_RS_TEST_GLOBAL_BIN !== undefined;
  if (!isGlobal) return { conflict: false };
  const manager = detectCurrentManager(env);
  const binDir = resolveGlobalBinDir(env, manager);
  if (!binDir) return { conflict: false };
  const executable = process.platform === 'win32' ? 'opencode-rs.cmd' : 'opencode-rs';
  const binPath = join(binDir, executable);
  if (!existsSync(binPath)) {
    try {
      lstatSync(binPath);
    } catch {
      return { conflict: false };
    }
  }
  const existing = classifyExistingBinary(binPath);
  if (!existing) return { conflict: false };
  // Allow same-package-manager reinstall or upgrade.
  if (existing.owner === manager) {
    return { conflict: false, owner: existing.owner, binPath, target: existing.target };
  }
  let guidance;
  if (existing.owner === 'homebrew') {
    guidance =
      `Homebrew currently owns ${binPath} (-> ${existing.target}).\n` +
      `To update via Homebrew, run: brew upgrade opencode-rs\n` +
      `To switch safely to ${manager}, first run: brew uninstall opencode-rs\n` +
      `Never use --force to overwrite another package manager's executable.`;
  } else if (existing.owner === 'bun') {
    guidance =
      `Bun currently owns ${binPath} (-> ${existing.target}).\n` +
      `To update via Bun, run: bun update -g opencode-rs\n` +
      `To switch safely to ${manager}, first run: bun remove -g opencode-rs\n` +
      `Never use --force to overwrite another package manager's executable.`;
  } else if (existing.owner === 'npm') {
    guidance =
      `npm currently owns ${binPath} (-> ${existing.target}).\n` +
      `To update via npm, run: npm update -g opencode-rs\n` +
      `To switch safely to ${manager}, first run: npm uninstall -g opencode-rs\n` +
      `Never use --force to overwrite another package manager's executable.`;
  } else if (existing.owner === 'standalone') {
    guidance =
      `The standalone installer currently owns ${binPath} (-> ${existing.target}).\n` +
      `To update it, run: opencode-rs upgrade\n` +
      `To switch safely to ${manager}, remove ${binPath} first or use an isolated prefix.`;
  } else {
    guidance =
      `An existing executable already occupies ${binPath} (${existing.target}).\n` +
      `Remove or relocate it, or install into an isolated prefix instead of using --force.`;
  }
  return { conflict: true, owner: existing.owner, manager, binPath, target: existing.target, guidance };
}

if (require.main === module) {
  const result = checkGlobalConflict(process.env);
  if (result.conflict) {
    console.error(`Refusing to overwrite existing opencode-rs installation:\n${result.guidance}`);
    process.exit(1);
  }
}

module.exports = { detectCurrentManager, resolveGlobalBinDir, classifyExistingBinary, checkGlobalConflict };
