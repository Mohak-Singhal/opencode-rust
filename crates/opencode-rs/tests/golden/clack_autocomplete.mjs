#!/usr/bin/env bun
// Records golden frames for clack's vanilla `autocomplete` and upstream's
// integration picker under Bun 1.4.4, FORCE_COLOR=1.
// Vanilla autocomplete takes explicit streams. The picker reads the real
// process stdio, so it is recorded in a subprocess (picker-runner.mjs)
// fed through pipes, exactly like a piped terminal session.
import { PassThrough } from "node:stream";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { autocomplete, isCancel } from "@clack/prompts";

const QUIESCE_MS = 90;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function waitQuiesce(getBuf) {
  for (;;) {
    const before = getBuf().length;
    await sleep(QUIESCE_MS);
    if (getBuf().length === before) return;
  }
}

async function recordWithStreams(makePrompt, keys) {
  const input = new PassThrough();
  const output = new PassThrough();
  const state = { buf: "" };
  output.on("data", (d) => { state.buf += d.toString(); });
  let settled = false; let value; let error;
  const promise = makePrompt(input, output);
  promise.then((v) => { settled = true; value = v; }, (e) => { settled = true; error = e; });
  const frames = [];
  await waitQuiesce(() => state.buf);
  frames.push(state.buf); state.buf = "";
  for (const k of keys) {
    input.write(k);
    await waitQuiesce(() => state.buf);
    frames.push(state.buf); state.buf = "";
    if (settled) break;
  }
  while (frames.length < keys.length + 1) frames.push("");
  frames.push("");
  if (!settled) await Promise.race([promise.catch(() => {}), sleep(500)]);
  return { frames, settled, value, error };
}

async function recordPicker(choices, kind, keys, { columns, rows } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "picker-rec-"));
  const resultPath = join(dir, "result.json");
  const env = {
    ...process.env,
    FORCE_COLOR: "1",
    PICKER_CASE: JSON.stringify({ choices, kind }),
    PICKER_RESULT: resultPath,
    ...(rows ? { PICKER_ROWS: String(rows) } : {}),
    ...(columns ? { PICKER_COLS: String(columns) } : {}),
  };
  const child = spawn("bun", [join(import.meta.dir, "picker-runner.mjs")], { env, stdio: ["pipe", "pipe", "pipe"] });
  const state = { buf: "" };
  child.stdout.on("data", (d) => { state.buf += d.toString(); });
  let errBuf = "";
  child.stderr.on("data", (d) => { errBuf += d.toString(); });
  const done = new Promise((r) => child.on("exit", r));
  const frames = [];
  await waitQuiesce(() => state.buf);
  frames.push(state.buf); state.buf = "";
  for (const k of keys) {
    if (child.exitCode !== null) break;
    child.stdin.write(k);
    await waitQuiesce(() => state.buf);
    frames.push(state.buf); state.buf = "";
    if (existsSync(resultPath)) break;
  }
  while (frames.length < keys.length + 1) frames.push("");
  frames.push("");
  if (child.exitCode === null) {
    await Promise.race([done, sleep(700)]);
    if (child.exitCode === null) child.kill("SIGKILL");
  }
  await done;
  let value; let error; let settled = existsSync(resultPath);
  if (settled) {
    const r = JSON.parse(readFileSync(resultPath, "utf8"));
    if (r.error) error = new Error(r.error);
    else if (r.cancel) value = { __cancel: true };
    else value = r.value;
  }
  if (!settled && errBuf) console.error("picker stderr:", errBuf.slice(0, 300));
  return { frames, settled, value, error };
}

function mapResult(kind, settled, value, error) {
  if (error) return `<error:${error.message}>`;
  if (!settled) return "<unresolved>";
  if (isCancel(value) || value?.__cancel) return "<cancel>";
  if (value === undefined) return "<undefined>";
  return value;
}

const DOWN = "\x1b[B";
const BS = "\x7f";
const CTRL_C = "\x03";
const ENTER = "\r";
const out = [];

const FRUITS = [
  { value: "apple", label: "Apple" },
  { value: "banana", label: "Banana" },
  { value: "cherry", label: "Cherry" },
  { value: "date", label: "Date" },
];
for (const c of [
  { kind: "autocomplete", opts: { message: "Pick a fruit", options: FRUITS }, keys: [ENTER] },
  { kind: "autocomplete", opts: { message: "Pick a fruit", options: FRUITS }, keys: ["ba", ENTER] },
  { kind: "autocomplete", opts: { message: "Pick a fruit", options: FRUITS }, keys: [DOWN, ENTER] },
  { kind: "autocomplete", opts: { message: "Pick a fruit", options: FRUITS, maxItems: 2 }, keys: [DOWN, DOWN, DOWN, ENTER] },
  { kind: "autocomplete", opts: { message: "Pick a fruit", options: FRUITS }, keys: [CTRL_C] },
]) {
  const { frames, settled, value, error } = await recordWithStreams(
    (input, output) => autocomplete({ message: c.opts.message, options: c.opts.options, maxItems: c.opts.maxItems, input, output }),
    c.keys,
  );
  if (!settled) console.error("UNRESOLVED", JSON.stringify(c));
  out.push({ ...c, frames, result: mapResult(c.kind, settled, value, error) });
}

const CHOICES = [
  { value: "github", label: "GitHub", category: "Popular", connected: true, hint: "Source control" },
  { value: "linear", label: "Linear", category: "Popular", connected: false },
  { value: "figma", label: "Figma", category: "Services", connected: false },
  { value: "docs-mcp", label: "Docs MCP", category: "MCP", connected: true },
  { value: "db-mcp", label: "Database MCP", category: "MCP", connected: false, hint: "local" },
];
for (const c of [
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, keys: [ENTER] },
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, keys: ["git", ENTER] },
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, keys: [DOWN, DOWN, ENTER] },
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, keys: ["zzzz", ENTER, BS, BS, BS, BS, ENTER] },
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, keys: [CTRL_C] },
  { kind: "picker", opts: { choices: CHOICES, kind: "integration" }, rows: 12, columns: 40, keys: [DOWN, DOWN, DOWN, ENTER] },
]) {
  const { frames, settled, value, error } = await recordPicker(c.opts.choices, c.opts.kind, c.keys, c);
  if (!settled) console.error("UNRESOLVED", JSON.stringify(c));
  const rec = { kind: c.kind, opts: c.opts, keys: c.keys, frames, result: mapResult(c.kind, settled, value, error) };
  if (c.rows !== undefined) rec.rows = c.rows;
  if (c.columns !== undefined) rec.columns = c.columns;
  out.push(rec);
}

console.log(JSON.stringify(out, null, 1));
