#!/usr/bin/env node
// Differential harness: pinned upstream OpenCode v2.4.6 vs this Rust port.
//
// Modes:
//   node scripts/differential/run.mjs --selftest   offline, fixtures only
//   node scripts/differential/run.mjs --help       usage
//   node scripts/differential/run.mjs              full mode (needs live servers)
//
// Full mode resolves the upstream ref (UPSTREAM_REF env, --upstream-ref, or
// /tmp/oc-ref-246), loads scripts/differential/corpus/*.json, and replays each
// case against both servers via the transport seam below. Exit codes:
//   0  all cases pass ("differential passed") / --help / --selftest pass
//   1  any case mismatches (first differing path is printed)
//   2  harness/configuration error (missing upstream ref, bad corpus,
//      unconfigured transport seam, unknown flags)

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compareResponses } from "./compare.mjs";
import { KNOWN_RULES, canonicalStringify, normalize, parsePathMask } from "./normalize.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const CORPUS_DIR = join(HERE, "corpus");
const FIXTURES_DIR = join(HERE, "fixtures");
const DEFAULT_UPSTREAM_REF = "/tmp/oc-ref-246";

const USAGE = `Usage: differential harness (pinned upstream OpenCode v2.4.6 vs this Rust port)

  node scripts/differential/run.mjs --selftest
      Offline selftest against stored fixtures in scripts/differential/fixtures/.
      Prints "differential selftest passed" only if the matching fixture passes
      AND the deliberately mismatched fixture is detected. No servers needed.

  node scripts/differential/run.mjs --help
      Print this differential usage text.

  node scripts/differential/run.mjs [--upstream-ref=PATH] [--upstream-url=URL] [--port-url=URL]
      Full differential run. Resolves the upstream ref (UPSTREAM_REF env, else
      --upstream-ref, else /tmp/oc-ref-246), loads corpus cases from
      scripts/differential/corpus/*.json, replays each case against both
      servers, normalizes dynamic fields, and compares status + body.
      Requires UPSTREAM_BASE_URL and PORT_BASE_URL (or --upstream-url /
      --port-url) pointing at running servers; without them the transport
      seam exits 2 with instructions. Exit 1 on any mismatch (first differing
      JSON path printed); prints "differential passed" only when all pass.

  Environment: UPSTREAM_REF, UPSTREAM_BASE_URL, PORT_BASE_URL
               (aliases: DIFFERENTIAL_UPSTREAM_URL, DIFFERENTIAL_PORT_URL)
`;

// ---------- corpus loading / validation ----------

function casesFromParsed(parsed, sourceName) {
  if (Array.isArray(parsed)) return parsed;
  if (parsed && Array.isArray(parsed.cases)) return parsed.cases;
  if (parsed && typeof parsed === "object") return [parsed];
  throw new Error(`${sourceName}: expected a case object, an array of cases, or {cases:[...]}`);
}

function validateCases(cases, sourceName) {
  const problems = [];
  cases.forEach((c, i) => {
    const where = `${sourceName} case[${i}]${c?.name ? ` (${c.name})` : ""}`;
    if (!c || typeof c !== "object") problems.push(`${where}: not an object`);
    else if (typeof c.name !== "string" || !c.name) problems.push(`${where}: missing string "name"`);
    else if (!c.request || typeof c.request.method !== "string" || typeof c.request.path !== "string") {
      problems.push(`${where}: missing request.method / request.path`);
    } else if (!c.request.path.startsWith("/")) {
      problems.push(`${where}: request.path must start with "/"`);
    }
    if (c?.expectStatus !== undefined && typeof c.expectStatus !== "number") {
      problems.push(`${where}: expectStatus must be a number`);
    }
    for (const rule of c?.normalize ?? []) {
      if (!KNOWN_RULES.has(rule) && !parsePathMask(rule)) {
        problems.push(`${where}: unknown normalize rule "${rule}" (known: ${[...KNOWN_RULES].join(", ")}, or a "$.path" mask)`);
      }
    }
  });
  return problems;
}

export function loadCorpus(dir = CORPUS_DIR) {
  if (!existsSync(dir)) return { cases: [], problems: [`corpus directory not found: ${dir}`] };
  const files = readdirSync(dir).filter((f) => f.endsWith(".json")).sort();
  const cases = [];
  const problems = [];
  for (const file of files) {
    const full = join(dir, file);
    try {
      const parsed = JSON.parse(readFileSync(full, "utf8"));
      const fileCases = casesFromParsed(parsed, file);
      problems.push(...validateCases(fileCases, file));
      cases.push(...fileCases);
    } catch (err) {
      problems.push(`${file}: ${err.message}`);
    }
  }
  return { cases, problems };
}

// ---------- transport seam (the ONLY live-server seam) ----------
// Everything above/below this seam (ref resolution, corpus loading,
// normalization, comparison, reporting, exit codes) is real and exercised by
// --selftest and by full mode up to this point. Later leaves plug real server
// spawning / provisioning in here: currently the caller must supply running
// servers via UPSTREAM_BASE_URL / PORT_BASE_URL. When neither is configured,
// main() exits 2 with instructions before calling fetchCase.

async function fetchCase(baseUrl, testCase) {
  const { method, path, body, headers } = testCase.request;
  const url = new URL(path, baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`);
  const init = { method: method.toUpperCase(), headers: { ...(headers ?? {}) } };
  if (body !== undefined && !["GET", "HEAD"].includes(init.method)) {
    init.headers["content-type"] ??= "application/json";
    init.body = typeof body === "string" ? body : JSON.stringify(body);
  }
  const res = await fetch(url, init);
  const text = await res.text();
  let parsed = text;
  try {
    parsed = JSON.parse(text);
  } catch {
    /* non-JSON body: compare as text */
  }
  return { status: res.status, body: parsed };
}

// ---------- selftest (fully offline) ----------

function assert(cond, message) {
  if (!cond) throw new Error(message);
}

function runSelftest() {
  // 1) Stored fixtures: matching pair must pass, mismatched pair MUST be caught.
  const fixtureFiles = readdirSync(FIXTURES_DIR).filter((f) => f.endsWith(".json")).sort();
  assert(fixtureFiles.length > 0, "no fixtures found in scripts/differential/fixtures/");
  let sawMatch = false;
  let sawMismatch = false;
  for (const file of fixtureFiles) {
    const fixture = JSON.parse(readFileSync(join(FIXTURES_DIR, file), "utf8"));
    assert(fixture.upstream && fixture.port, `${file}: fixture needs upstream and port responses`);
    const result = compareResponses(fixture.upstream, fixture.port, { normalize: fixture.normalize ?? [] });
    if (fixture.expectPass === false) {
      sawMismatch = true;
      // Negative control: if the comparator ever stops detecting this pair,
      // the selftest itself must fail.
      assert(!result.pass, `${file}: deliberately mismatched fixture was NOT detected (firstDiff=${JSON.stringify(result.firstDiff)})`);
    } else {
      sawMatch = true;
      assert(result.pass, `${file}: matching fixture failed comparison: ${JSON.stringify(result.firstDiff)}`);
    }
  }
  assert(sawMatch, "no passing fixture found (need a fixture with expectPass !== false)");
  assert(sawMismatch, "no negative-control fixture found (need a fixture with expectPass:false)");

  // 2) Tricky comparator cases, asserted in code.
  const cmp = (u, p, rules = []) => compareResponses({ status: 200, body: u }, { status: 200, body: p }, { normalize: rules });

  // Key order must not matter.
  assert(cmp({ a: 1, b: { c: 2, d: 3 } }, { b: { d: 3, c: 2 }, a: 1 }).pass, "key order affected comparison");

  // Nested array diff is reported at the exact path.
  const nested = cmp({ a: [1, [2, 3]] }, { a: [1, [2, 4]] });
  assert(!nested.pass && nested.firstDiff.path === "$.a[1][1]", `nested-array diff path wrong: ${JSON.stringify(nested.firstDiff)}`);
  const lenDiff = cmp({ a: [1, 2] }, { a: [1] });
  assert(!lenDiff.pass && lenDiff.firstDiff.path === "$.a", `array-length diff path wrong: ${JSON.stringify(lenDiff.firstDiff)}`);

  // No numeric tolerance.
  const num = cmp({ v: 1 }, { v: 1.000001 });
  assert(!num.pass && num.firstDiff.path === "$.v", `numeric tolerance leaked: ${JSON.stringify(num)}`);

  // Missing / extra keys are detected at the key's path.
  const missing = cmp({ a: 1, b: 2 }, { a: 1 });
  assert(!missing.pass && missing.firstDiff.path === "$.b", `missing-key diff wrong: ${JSON.stringify(missing.firstDiff)}`);
  const extra = cmp({ a: 1 }, { a: 1, b: 2 });
  assert(!extra.pass && extra.firstDiff.path === "$.b", `extra-key diff wrong: ${JSON.stringify(extra.firstDiff)}`);

  // Status mismatch is detected before body comparison.
  const status = compareResponses({ status: 200, body: {} }, { status: 500, body: {} });
  assert(!status.pass && status.firstDiff.path === "$status", `status diff wrong: ${JSON.stringify(status.firstDiff)}`);

  // Type mismatch (array vs object, string vs number) is detected.
  assert(!cmp({ a: [1] }, { a: { 0: 1 } }).pass, "array-vs-object type mismatch not detected");
  assert(!cmp({ a: "1" }, { a: 1 }).pass, "string-vs-number type mismatch not detected");

  // Dynamic fields are masked only when the rule is present.
  const dyn = (rules) =>
    cmp(
      { id: "ses_01JAX3KQ7Z9T2M4N6P8QRSTVWY", at: "2026-01-01T00:00:00Z", durationMs: 10, ref: "01ARZ3NDEKTSV4RRFFQ69G5FAV", u: "550e8400-e29b-41d4-a716-446655440000", streamId: "stream_a1b2" },
      { id: "ses_01JBXYZABCDEFGHIJKLMNPQR", at: "2027-06-06T06:06:06Z", durationMs: 999, ref: "01BX5ZZKBKACTAV9WEVGEMMVRZ", u: "7c9e6679-7425-40de-944b-e07fc1f90ae7", streamId: "stream_z9y8" },
      rules,
    );
  assert(dyn(["ids", "timestamps", "durations", "stream-ids"]).pass, "normalization failed to mask dynamic fields");
  assert(!dyn([]).pass, "dynamic fields compared equal without any normalize rules");

  // Plain snake_case words are not dynamic ids, even with the ids rule on.
  assert(
    !cmp({ v: "experimental_session_context_usage" }, { v: "other_long_snake_value" }, ["ids"]).pass,
    "ids rule over-masked a plain snake_case string",
  );

  // Path masks pin one field regardless of its shape.
  assert(
    cmp({ session: { id: "anything-1" } }, { session: { id: "something-else" } }, ["$.session.id"]).pass,
    "path mask $.session.id did not mask the field",
  );

  // Canonical JSON is stable across key orderings.
  assert(
    canonicalStringify({ b: 1, a: { d: 4, c: 3 } }) === canonicalStringify({ a: { c: 3, d: 4 }, b: 1 }),
    "canonicalStringify is not stable across key orders",
  );
  assert(normalize({ b: 1, a: 2 }, []).hasOwnProperty("a"), "normalize sanity check failed");

  console.log("differential selftest passed");
}

// ---------- full mode ----------

function parseFlags(args) {
  const flags = {};
  const rest = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    const eq = arg.startsWith("--") ? arg.indexOf("=") : -1;
    const name = eq > 0 ? arg.slice(0, eq) : arg;
    const inlineValue = eq > 0 ? arg.slice(eq + 1) : undefined;
    if (["--upstream-ref", "--upstream-url", "--port-url"].includes(name)) {
      const value = inlineValue ?? args[++i];
      if (value === undefined) return { error: `${name} requires a value` };
      flags[name.slice(2)] = value;
    } else if (arg.startsWith("--") || arg.startsWith("-")) {
      return { error: `unknown flag: ${arg}` };
    } else {
      rest.push(arg);
    }
  }
  if (rest.length > 0) return { error: `unexpected positional arguments: ${rest.join(" ")}` };
  return { flags };
}

async function main() {
  const args = process.argv.slice(2);

  if (args.includes("--help") || args.includes("-h")) {
    console.log(USAGE);
    return;
  }
  if (args.includes("--selftest")) {
    try {
      runSelftest();
    } catch (err) {
      console.error(`differential selftest failed: ${err.message}`);
      process.exit(1);
    }
    return;
  }

  const { flags, error } = parseFlags(args);
  if (error) {
    console.error(`differential: ${error}\n${USAGE}`);
    process.exit(2);
  }

  // Resolve upstream ref (must exist before anything else in full mode).
  const upstreamRef = flags["upstream-ref"] || process.env.UPSTREAM_REF || DEFAULT_UPSTREAM_REF;
  if (!existsSync(upstreamRef) || !statSync(upstreamRef).isDirectory()) {
    console.error(
      `differential: upstream ref not found at ${upstreamRef}. ` +
        `Set UPSTREAM_REF to a pinned upstream OpenCode v2.4.6 checkout (or pass --upstream-ref=PATH).`,
    );
    process.exit(2);
  }
  console.log(`differential: upstream ref ${upstreamRef}`);

  // Load + validate corpus (real logic, exercised even when servers are absent).
  const { cases, problems } = loadCorpus();
  if (problems.length > 0) {
    for (const p of problems) console.error(`differential: corpus error: ${p}`);
    process.exit(2);
  }
  if (cases.length === 0) {
    console.error(`differential: no corpus cases found in ${CORPUS_DIR} (expected at least one *.json case)`);
    process.exit(2);
  }
  console.log(`differential: loaded ${cases.length} corpus case(s) from ${CORPUS_DIR}`);

  // --- transport seam: servers must be configured by the caller ---
  const upstreamBase = flags["upstream-url"] || process.env.UPSTREAM_BASE_URL || process.env.DIFFERENTIAL_UPSTREAM_URL;
  const portBase = flags["port-url"] || process.env.PORT_BASE_URL || process.env.DIFFERENTIAL_PORT_URL;
  if (!upstreamBase || !portBase) {
    console.error(
      `differential: live transport seam not configured. ` +
        `Start pinned upstream v2.4.6 (from ${upstreamRef}) and this Rust port, then set ` +
        `UPSTREAM_BASE_URL and PORT_BASE_URL (e.g. http://127.0.0.1:4096 and http://127.0.0.1:4097) ` +
        `or pass --upstream-url/--port-url, and re-run.`,
    );
    process.exit(2);
  }

  let failures = 0;
  for (const testCase of cases) {
    let upstream;
    let port;
    try {
      upstream = await fetchCase(upstreamBase, testCase);
      port = await fetchCase(portBase, testCase);
    } catch (err) {
      failures++;
      console.log(`FAIL ${testCase.name}: transport error: ${err.message}`);
      continue;
    }
    if (testCase.expectStatus !== undefined && (upstream.status !== testCase.expectStatus || port.status !== testCase.expectStatus)) {
      failures++;
      console.log(
        `FAIL ${testCase.name}: expected status ${testCase.expectStatus}, got upstream ${upstream.status} / port ${port.status}`,
      );
      continue;
    }
    const result = compareResponses(upstream, port, { normalize: testCase.normalize ?? [] });
    if (result.pass) {
      console.log(`PASS ${testCase.name}`);
    } else {
      failures++;
      const d = result.firstDiff;
      console.log(
        `FAIL ${testCase.name}: first diff at ${d.path} (${d.reason}) upstream=${JSON.stringify(d.upstream)} port=${JSON.stringify(d.port)}`,
      );
    }
  }

  if (failures > 0) {
    console.error(`differential: ${failures} case(s) failed`);
    process.exit(1);
  }
  console.log("differential passed");
}

await main();
