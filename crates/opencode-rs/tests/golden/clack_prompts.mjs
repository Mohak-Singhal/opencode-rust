#!/usr/bin/env bun
// Records golden frames from @clack/prompts 1.0.0-alpha.1 (the version pinned by
// upstream opencode packages/cli + packages/ai), FORCE_COLOR=1, piped streams.
// Frame 0 = bytes before the first key; frame i = bytes after keys[i-1], segmented
// by output quiescence. Prompt functions run for real; nothing is synthesised.
import { PassThrough } from "node:stream";
import { select, multiselect, text, password, confirm, autocomplete, isCancel } from "@clack/prompts";

const QUIESCE_MS = 90;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitQuiesce(state) {
  for (;;) {
    const before = state.buf.length;
    await sleep(QUIESCE_MS);
    if (state.buf.length === before) return;
  }
}

async function record(kind, makePrompt, keys, { columns, rows } = {}) {
  const input = new PassThrough();
  const output = new PassThrough();
  if (columns !== undefined) output.columns = columns;
  if (rows !== undefined) output.rows = rows;
  const state = { buf: "" };
  output.on("data", (d) => { state.buf += d.toString(); });

  const promise = makePrompt(input, output);
  let settled = false; let value; let error;
  promise.then((v) => { settled = true; value = v; }, (e) => { settled = true; error = e; });

  const frames = [];
  await waitQuiesce(state);
  frames.push(state.buf); state.buf = "";
  for (const k of keys) {
    input.write(k);
    await waitQuiesce(state);
    frames.push(state.buf); state.buf = "";
    if (settled) break;
  }
  // pad with empty frames to keys.length + 1 (final frame is always "")
  while (frames.length < keys.length + 1) frames.push("");
  frames.push("");
  if (!settled) await Promise.race([promise.catch(() => {}), sleep(500)]);
  let result;
  if (error) result = `<error:${error.message}>`;
  else if (!settled) result = "<unresolved>";
  else if (isCancel(value)) result = "<cancel>";
  else if (value === undefined) result = "<undefined>";
  else result = value;
  return { frames, result, settled };
}

const required = (v) => (v && v.length ? undefined : "Required");
const cases = [];
function add(caseObj) { cases.push(caseObj); }

async function runCase(c) {
  const { kind, opts, keys, ...rest } = c;
  const streams = { input: undefined, output: undefined };
  const make = (input, output) => {
    const s = { input, output };
    switch (kind) {
      case "select": return select({ message: opts.message, options: opts.options, initialValue: opts.initialValue, ...s });
      case "multiselect": return multiselect({ message: opts.message, options: opts.options, initialValues: opts.initialValues, required: opts.required ?? true, ...s });
      case "text": return text({ message: opts.message, placeholder: opts.placeholder, initialValue: opts.initialValue, validate: opts._validate ? required : undefined, ...s });
      case "password": return password({ message: opts.message, validate: opts._validate ? required : undefined, ...s });
      case "confirm": return confirm({ message: opts.message, initialValue: opts.initialValue ?? true, ...s });
      case "autocomplete": return autocomplete({ message: opts.message, options: opts.options, maxItems: opts.maxItems, ...s });
      default: throw new Error("kind " + kind);
    }
  };
  const { frames, result, settled } = await record(kind, make, keys, rest);
  const out = { kind, opts, ...rest, keys, frames, result };
  if (!settled) console.error("UNRESOLVED", JSON.stringify(c));
  return out;
}

const OPTS_RGB = [
  { value: "red", label: "Red" },
  { value: "green", label: "Green" },
  { value: "blue", label: "Blue" },
];
add({ kind: "select", opts: { message: "Pick a color", options: OPTS_RGB }, keys: ["\r"] });
add({ kind: "select", opts: { message: "Pick a destination", options: [
  { value: "alpha", label: "Alpha", hint: "first" },
  { value: "beta", label: "Beta", hint: "second" },
  { value: "gamma", label: "Gamma" },
], initialValue: "beta" }, keys: ["\x1b[B", "\r"] });
add({ kind: "select", opts: { message: "Pick a color", options: OPTS_RGB }, keys: ["\x1b[A", "\r"] });
add({ kind: "select", opts: { message: "Pick a color", options: OPTS_RGB }, keys: ["\x03"] });

const OPTS_TOPPINGS = [
  { value: "cheese", label: "Cheese" },
  { value: "bacon", label: "Bacon" },
  { value: "onion", label: "Onion" },
];
add({ kind: "multiselect", opts: { message: "Choose toppings", options: OPTS_TOPPINGS, initialValues: ["cheese"] }, keys: [" ", "\x1b[B", " ", "\r"] });
add({ kind: "multiselect", opts: { message: "Choose toppings", options: OPTS_TOPPINGS, required: true }, keys: ["\r", " ", "\r"] });
add({ kind: "multiselect", opts: { message: "Choose toppings", options: OPTS_TOPPINGS }, keys: ["\x03"] });

add({ kind: "text", opts: { message: "Your name", placeholder: "Type here" }, keys: ["ada", "\r"] });
add({ kind: "text", opts: { message: "Edit the word", initialValue: "abc" }, keys: ["d", "\x7f", "\r"] });
add({ kind: "text", opts: { message: "Your name", _validate: true, placeholder: "Type here" }, keys: ["\r", "x", "\r"] });
add({ kind: "text", opts: { message: "Your name" }, keys: ["hi", "\x03"] });

add({ kind: "password", opts: { message: "Secret" }, keys: ["s3cret", "\r"] });
add({ kind: "password", opts: { message: "Secret", _validate: true }, keys: ["\r", "pw", "\r"] });

add({ kind: "confirm", opts: { message: "Continue?", initialValue: true }, keys: ["\r"] });
add({ kind: "confirm", opts: { message: "Continue?", initialValue: true }, keys: ["\x1b[D", "\r"] });
add({ kind: "confirm", opts: { message: "Continue?" }, keys: ["\x03"] });

const out = [];
for (const c of cases) out.push(await runCase(c));
console.log(JSON.stringify(out, null, 1));
