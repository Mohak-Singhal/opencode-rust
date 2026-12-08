#!/usr/bin/env node
// Differential harness: pinned upstream OpenCode v2.4.6 vs this Rust port.
//
// Modes:
//   node scripts/differential/run.mjs --selftest   offline, fixtures only
//   node scripts/differential/run.mjs --help       usage
//   node scripts/differential/run.mjs              full mode (needs live servers)
//
// Full mode resolves the upstream ref (UPSTREAM_REF env, --upstream-ref, or
// $HOME/oc-ref-246 (fallback /tmp/oc-ref-246)), loads scripts/differential/corpus/*.json, and replays each
// case against both servers via the transport seam below. Exit codes:
//   0  all cases pass ("differential passed") / --help / --selftest pass
//   1  any case mismatches (first differing path is printed)
//   2  harness/configuration error (missing upstream ref, bad corpus,
//      unconfigured transport seam, unknown flags)

import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compareResponses } from "./compare.mjs";
import { KNOWN_RULES, canonicalStringify, normalize, parsePathMask } from "./normalize.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const CORPUS_DIR = join(HERE, "corpus");
const FIXTURES_DIR = join(HERE, "fixtures");
const REPO_ROOT = join(HERE, "..", "..");
const DEFAULT_UPSTREAM_REF =
  process.env.HOME && existsSync(join(process.env.HOME, "oc-ref-246"))
    ? join(process.env.HOME, "oc-ref-246")
    : "/tmp/oc-ref-246";
const DEFAULT_PORT_BINARY = join(
  process.env.CARGO_TARGET_DIR ?? join(REPO_ROOT, "target"),
  "debug",
  "opencode-rs",
);

const USAGE = `Usage: differential harness (pinned upstream OpenCode v2.4.6 vs this Rust port)

  node scripts/differential/run.mjs --selftest
      Offline selftest against stored fixtures in scripts/differential/fixtures/.
      Prints "differential selftest passed" only if the matching fixture passes
      AND the deliberately mismatched fixture is detected. No servers needed.

  node scripts/differential/run.mjs --help
      Print this differential usage text.

  node scripts/differential/run.mjs [--upstream-ref=PATH] [--port-binary=PATH]
      Full differential run. Provisions pinned upstream v2.4.6 (UPSTREAM_REF env,
      else --upstream-ref, else $HOME/oc-ref-246 (fallback /tmp/oc-ref-246); spawned via bun from its CLI
      entrypoint) and this port (opencode-rs binary: --port-binary, else PORT_BINARY env,
      else $CARGO_TARGET_DIR/debug/opencode-rs, else target/debug/opencode-rs) as foreground
      servers on free loopback ports with per-side temp HOME/XDG dirs, captures
      each server's generated password, polls /api/info until ready, replays
      corpus cases with per-side Basic auth, then tears both servers down
      (process groups) and removes the temp homes. Exit 1 on any mismatch
      (first differing JSON path printed); prints "differential passed" only
      when all pass.

  Environment: UPSTREAM_REF, PORT_BINARY
               (UPSTREAM_BASE_URL / PORT_BASE_URL and --upstream-url / --port-url
               are accepted as aliases for pre-running servers; when both are
               set the harness reuses them instead of provisioning.)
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

// ---------- live provisioning (upstream v2.4.6 + port) ----------
// Both servers run in foreground `serve` mode on free loopback ports with
// per-side temp HOME/XDG dirs. No password env is set, so each server
// generates its own password and prints `server password <...>` +
// `server listening on <url>` to stdout (upstream server-process.ts:228;
// port serve.rs). Teardown kills each process group and removes the temp
// homes, on success and on failure alike.

function freePort() {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

async function waitForLocationReady(baseUrl, password, locationDir, timeoutMs = 120_000) {
  const sep = baseUrl.includes("?") ? "&" : "?";
  const url = `${baseUrl}${sep}location[directory]=${encodeURIComponent(locationDir)}`;
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(new URL("/api/agent", url), {
        headers: {
          authorization: basicAuth(password),
          "x-opencode-directory": encodeURIComponent(locationDir),
        },
      });
      if (res.ok) return;
      lastErr = new Error(`GET /api/agent -> ${res.status}`);
    } catch (err) {
      lastErr = err;
    }
    await sleep(250);
  }
  throw new Error(`location not ready within ${timeoutMs}ms (${lastErr?.message ?? "unknown"})`);
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function basicAuth(password) {
  return `Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`;
}

/** Scrub inherited password/home so each side generates its own password
 * inside its temp home; OPENCODE_TEST_HOME pins the reported home on both
 * sides (upstream global.ts:17, port global.rs). */
const SECRET_ENV_RE =
  /^(OPENCODE_|XDG_|ANTHROPIC_API_KEY|OPENAI_API_KEY|GOOGLE_API_KEY|GEMINI_API_KEY|AWS_|AZURE_|GITHUB_TOKEN|GH_TOKEN|GITLAB_TOKEN|NPM_TOKEN|HF_TOKEN|CLOUDFLARE_|SLACK_TOKEN|DISCORD_|TELEGRAM_|HUGGINGFACE_|MISTRAL_|DEEPSEEK_|GROQ_|OPENROUTER_|XAI_API_KEY|BRAVE_|EXA_|TAVILY_|PERPLEXITY_|COHERE_|AI_|NVIDIA_|TOGETHER_|FIREWORKS_|REPLICATE_|STABILITY_|ELEVENLABS_|PINECONE_|SUPABASE_|VERCEL_|NETLIFY_|RAILWAY_|FLY_)/;

/** Per-side environment: a copy of the caller's env for PATH/toolchain
 * basics, minus every secret/config input, with HOME/XDG/TEST_HOME pinned
 * to the side's temp home. `pwd.homedir()` consumers (e.g. macOS os.homedir
 * via libuv) read the passwd entry, not $HOME, so OPENCODE_TEST_HOME —
 * honored by both Global implementations — is what actually pins the home;
 * HOME is set as well for $HOME readers. cwd is shared by both sides. */
function serverEnv(callerEnv, sideDir) {
  const env = {};
  for (const [k, v] of Object.entries(callerEnv)) {
    if (SECRET_ENV_RE.test(k) || k === "OPENCODE_PASSWORD" || k === "OPENCODE_SERVER_PASSWORD") {
      continue;
    }
    env[k] = v;
  }
  env.HOME = sideDir;
  env.OPENCODE_TEST_HOME = sideDir;
  env.XDG_DATA_HOME = join(sideDir, ".local", "share");
  env.XDG_CACHE_HOME = join(sideDir, ".cache");
  env.XDG_CONFIG_HOME = join(sideDir, ".config");
  env.XDG_STATE_HOME = join(sideDir, ".local", "state");
  env.NO_PROXY = "127.0.0.1,localhost,::1";
  env.no_proxy = env.NO_PROXY;
  delete env.PWD;
  delete env.OLDPWD;
  return env;
}
const PASSWORD_RE = /server password (.+)$/m;
const LISTENING_RE = /server listening on (\S+)$/m;

function spawnServer(label, command, args, env, cwd) {
  const child = spawn(command, args, {
    env,
    cwd,
    detached: true, // own process group: teardown kills the whole group
    stdio: ["ignore", "pipe", "pipe"],
  });
  const state = {
    label,
    child,
    buffer: "",
    password: null,
    baseUrl: null,
    error: null,
  };
  const onData = (chunk) => {
    state.buffer += chunk.toString();
    if (state.buffer.length > 1_000_000) state.buffer = state.buffer.slice(-200_000);
    const pw = state.buffer.match(PASSWORD_RE);
    if (pw) state.password = pw[1].trim();
    const url = state.buffer.match(LISTENING_RE);
    if (url) state.baseUrl = url[1].trim();
  };
  child.stdout.on("data", onData);
  child.stderr.on("data", onData);
  child.on("error", (err) => {
    state.error = err;
  });
  return state;
}

async function waitReady(state, timeoutMs = 120_000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    if (state.error) throw new Error(`${state.label} failed to spawn: ${state.error.message}`);
    if (state.child.exitCode !== null) {
      throw new Error(
        `${state.label} exited early (code ${state.child.exitCode}). Output tail:\n${state.buffer.slice(-2000)}`,
      );
    }
    if (state.password && state.baseUrl) {
      try {
        const res = await fetch(new URL("/api/info", state.baseUrl), {
          headers: { authorization: basicAuth(state.password) },
        });
        if (res.ok) return;
        lastErr = new Error(`GET /api/info -> ${res.status}`);
      } catch (err) {
        lastErr = err;
      }
    }
    await sleep(250);
  }
  throw new Error(
    `${state.label} not ready within ${timeoutMs}ms (${lastErr?.message ?? "no password/listening line yet"}). Output tail:\n${state.buffer.slice(-2000)}`,
  );
}

async function teardown(state) {
  const { child } = state ?? {};
  if (!child || child.exitCode !== null) return;
  try {
    process.kill(-child.pid, "SIGTERM");
  } catch {
    try {
      child.kill("SIGTERM");
    } catch {
      /* already gone */
    }
  }
  const exited = await Promise.race([
    new Promise((resolve) => child.once("exit", resolve)),
    sleep(5_000).then(() => null),
  ]);
  if (exited === null) {
    try {
      process.kill(-child.pid, "SIGKILL");
    } catch {
      try {
        child.kill("SIGKILL");
      } catch {
        /* already gone */
      }
    }
    await Promise.race([new Promise((resolve) => child.once("exit", resolve)), sleep(5_000)]);
  }
}

async function provisionServers(upstreamRef, portBinary) {
  const cwd = mkdtempSync(join(tmpdir(), "opencode-differential-cwd-"));
  const upstreamHome = mkdtempSync(join(tmpdir(), "opencode-differential-upstream-"));
  const portHome = mkdtempSync(join(tmpdir(), "opencode-differential-port-"));
  const cleanupDirs = [cwd, upstreamHome, portHome];
  let upstream = null;
  let port = null;
  try {
    const [upstreamPort, portPort] = await Promise.all([freePort(), freePort()]);
    const cliEntry = join(upstreamRef, "packages", "cli", "src", "index.ts");
    upstream = spawnServer(
      "upstream",
      "bun",
      [cliEntry, "serve", "--hostname", "127.0.0.1", "--port", String(upstreamPort)],
      serverEnv(process.env, upstreamHome),
      cwd,
    );
    port = spawnServer(
      "port",
      portBinary,
      ["serve", "--hostname", "127.0.0.1", "--port", String(portPort)],
      serverEnv(process.env, portHome),
      cwd,
    );
    await Promise.all([waitReady(upstream), waitReady(port)]);
    await waitForLocationReady(upstream.baseUrl, upstream.password, cwd);
    await waitForLocationReady(port.baseUrl, port.password, cwd);
    console.log(`differential: upstream ready at ${upstream.baseUrl} (temp home ${upstreamHome})`);
    console.log(`differential: port ready at ${port.baseUrl} (temp home ${portHome})`);
    return {
      cwd,
      upstreamHome,
      portHome,
      upstreamBase: upstream.baseUrl,
      portBase: port.baseUrl,
      upstreamPassword: upstream.password,
      portPassword: port.password,
      async teardownAll() {
        await teardown(upstream);
        await teardown(port);
        for (const dir of cleanupDirs) {
          try {
            rmSync(dir, { recursive: true, force: true });
          } catch {
            /* best effort */
          }
        }
      },
    };
  } catch (err) {
    await teardown(upstream);
    await teardown(port);
    for (const dir of cleanupDirs) {
      try {
        rmSync(dir, { recursive: true, force: true });
      } catch {
        /* best effort */
      }
    }
    throw err;
  }
}

// ---------- transport seam (the ONLY live-server seam) ----------

async function fetchCase(baseUrl, testCase, password, locationDir) {
  const { method, path, body, headers } = testCase.request;
  const url = new URL(path, baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`);
  const init = { method: method.toUpperCase(), headers: { ...(headers ?? {}) } };
  if (testCase.request.location !== undefined && locationDir) {
    const locDir = testCase.request.location === true ? locationDir : testCase.request.location;
    init.headers["x-opencode-directory"] = encodeURIComponent(locDir);
  }
  if (password && init.headers.authorization === undefined && init.headers.Authorization === undefined) {
    init.headers.authorization = basicAuth(password);
  }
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
  if (parsed && typeof parsed === "object") {
    parsed = substituteHome(parsed, testCase._sideHome);
  }
  return { status: res.status, body: parsed };
}

function substituteHome(value, home) {
  if (!home) return value;
  if (typeof value === "string") return value.split(home).join("<HOME>");
  if (Array.isArray(value)) return value.map((v) => substituteHome(v, home));
  if (value && typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = substituteHome(v, home);
    return out;
  }
  return value;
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
    if (["--upstream-ref", "--upstream-url", "--port-url", "--port-binary"].includes(name)) {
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

  // --- live provisioning: spawn both servers (or reuse configured ones) ---
  const presetUpstream = flags["upstream-url"] || process.env.UPSTREAM_BASE_URL || process.env.DIFFERENTIAL_UPSTREAM_URL;
  const presetPort = flags["port-url"] || process.env.PORT_BASE_URL || process.env.DIFFERENTIAL_PORT_URL;
  const presetPasswords = {
    upstream: process.env.UPSTREAM_PASSWORD,
    port: process.env.PORT_PASSWORD,
  };
  let upstreamBase = presetUpstream;
  let portBase = presetPort;
  let upstreamPassword = presetPasswords.upstream;
  let portPassword = presetPasswords.port;
  let provisioned = null;
  if (!presetUpstream || !presetPort) {
    const portBinary = flags["port-binary"] || process.env.PORT_BINARY || DEFAULT_PORT_BINARY;
    if (!existsSync(portBinary)) {
      console.error(
        `differential: port binary not found at ${portBinary}. Build it first: ` +
          `CARGO_BUILD_JOBS=1 cargo build -p opencode-rs --bin opencode-rs (then point PORT_BINARY/--port-binary at it).`,
      );
      process.exit(2);
    }
    try {
      provisioned = await provisionServers(upstreamRef, portBinary);
    } catch (err) {
      console.error(`differential: server provisioning failed: ${err.message}`);
      process.exit(2);
    }
    upstreamBase = provisioned.upstreamBase;
    portBase = provisioned.portBase;
    upstreamPassword = provisioned.upstreamPassword;
    portPassword = provisioned.portPassword;
  }

  let failures = 0;
  try {
    for (const testCase of cases) {
      let upstream;
      let port;
      try {
        upstream = await fetchCase(upstreamBase, { ...testCase, _sideHome: provisioned?.upstreamHome }, upstreamPassword, provisioned?.cwd);
        port = await fetchCase(portBase, { ...testCase, _sideHome: provisioned?.portHome }, portPassword, provisioned?.cwd);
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
  } finally {
    if (provisioned) await provisioned.teardownAll();
  }

  if (failures > 0) {
    console.error(`differential: ${failures} case(s) failed`);
    process.exit(1);
  }
  console.log("differential passed");
}

await main();
