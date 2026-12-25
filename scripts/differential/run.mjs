#!/usr/bin/env node
// Differential harness: pinned upstream OpenCode v2.6.7 vs this Rust port.
//
// Modes:
//   node scripts/differential/run.mjs --selftest   offline, fixtures only
//   node scripts/differential/run.mjs --help       usage
//   node scripts/differential/run.mjs              full mode (needs live servers)
//
// Full mode resolves the upstream ref (UPSTREAM_REF env, --upstream-ref, or
// $HOME/oc-ref-267 (fallback /tmp/oc-ref-267)), loads scripts/differential/corpus/*.json, and replays each
// case against both servers via the transport seam below. Exit codes:
//   0  all cases pass ("differential passed") / --help / --selftest pass
//   1  any case mismatches (first differing path is printed)
//   2  harness/configuration error (missing upstream ref, bad corpus,
//      unconfigured transport seam, unknown flags)

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
import { createServer as createHttpServer } from "node:http";
import { createServer, connect as netConnect } from "node:net";
import { TLSSocket, createSecureContext } from "node:tls";
import { loadavg, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compareResponses } from "./compare.mjs";
import { KNOWN_RULES, canonicalStringify, normalize, parsePathMask } from "./normalize.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const CORPUS_DIR = join(HERE, "corpus");
const FIXTURES_DIR = join(HERE, "fixtures");
const REPO_ROOT = join(HERE, "..", "..");
const DEFAULT_UPSTREAM_REF =
  process.env.HOME && existsSync(join(process.env.HOME, "oc-ref-267"))
    ? join(process.env.HOME, "oc-ref-267")
    : "/tmp/oc-ref-267";
const DEFAULT_PORT_BINARY = join(
  process.env.CARGO_TARGET_DIR ?? join(REPO_ROOT, "target"),
  "debug",
  "opencode-rs",
);

const USAGE = `Usage: differential harness (pinned upstream OpenCode v2.6.7 vs this Rust port)

  node scripts/differential/run.mjs --selftest
      Offline selftest against stored fixtures in scripts/differential/fixtures/.
      Prints "differential selftest passed" only if the matching fixture passes
      AND the deliberately mismatched fixture is detected. No servers needed.

  node scripts/differential/run.mjs --help
      Print this differential usage text.

  node scripts/differential/run.mjs [--upstream-ref=PATH] [--port-binary=PATH]
      Full differential run. Provisions pinned upstream v2.6.7 (UPSTREAM_REF env,
      else --upstream-ref, else $HOME/oc-ref-267 (fallback /tmp/oc-ref-267); spawned via bun from its CLI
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
    else if (!c.ws && (!c.request || typeof c.request.method !== "string" || typeof c.request.path !== "string")) {
      problems.push(`${where}: missing request.method / request.path (or a "ws" case)`);
    } else if (c.request && typeof c.request.path === "string" && !c.request.path.startsWith("/")) {
      problems.push(`${where}: request.path must start with "/"`);
    }
    if (c?.ws !== undefined && (typeof c.ws?.path !== "string" || !c.ws.path.startsWith("/"))) {
      problems.push(`${where}: ws.path must be a string starting with "/"`);
    }
    if (c?.expectStatus !== undefined && typeof c.expectStatus !== "number") {
      problems.push(`${where}: expectStatus must be a number`);
    }
    if (c?.streamFrames !== undefined && (!Number.isInteger(c.streamFrames) || c.streamFrames < 1)) {
      problems.push(`${where}: streamFrames must be a positive integer`);
    }
    if (c?.streamTrigger !== undefined && (typeof c.streamTrigger !== "object" || c.streamTrigger === null)) {
      problems.push(`${where}: streamTrigger must be an object`);
    }
    if (c?.setup !== undefined) {
      if (!Array.isArray(c.setup)) problems.push(`${where}: setup must be an array`);
      else c.setup.forEach((s, j) => {
        if (s?.writeFile) {
          if (typeof s.writeFile.path !== "string") problems.push(`${where} setup[${j}]: writeFile needs a string path`);
        } else if (s?.waitStubHits !== undefined) {
          if (typeof s.waitStubHits !== "number" || s.waitStubHits < 1) problems.push(`${where} setup[${j}]: waitStubHits must be a positive number`);
        } else if (s?.waitStubChunks !== undefined) {
          if (typeof s.waitStubChunks !== "number" || s.waitStubChunks < 1) problems.push(`${where} setup[${j}]: waitStubChunks must be a positive number`);
        } else if (s?.waitPortFree !== undefined) {
          if (typeof s.waitPortFree !== "number" || s.waitPortFree < 1 || s.waitPortFree > 65535) problems.push(`${where} setup[${j}]: waitPortFree must be a valid port number`);
        } else if (s?.fetchAuthorizeUrl !== undefined) {
          if (typeof s.fetchAuthorizeUrl !== "string" || !s.fetchAuthorizeUrl) problems.push(`${where} setup[${j}]: fetchAuthorizeUrl must be a non-empty string`);
        } else if (!s || typeof s !== "object" || typeof s.request?.method !== "string" || typeof s.request?.path !== "string") {
          problems.push(`${where} setup[${j}]: needs request.method / request.path (or writeFile/waitStubHits/waitPortFree/fetchAuthorizeUrl)`);
        }
        for (const [varName, path] of Object.entries(s?.capture ?? {})) {
          if (typeof path !== "string" || !path.startsWith("$")) problems.push(`${where} setup[${j}]: capture "${varName}" must be a "$…" path`);
        }
      });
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
  const files = readdirSync(dir).filter((f) => f.endsWith(".json") && !f.startsWith("._")).sort();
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

// ---------- live provisioning (upstream v2.6.7 + port) ----------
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
      if (res.ok) {
        // Ready means fully activated, not just HTTP-ok: upstream answers with an
        // empty agent list while its location plugins are still activating, and
        // the browser plugin's agent transform (which appends its deny rules)
        // lands after the built-in agents appear. Returning at the first ok
        // made the agent cases race that activation (5 upstream rules vs the
        // port's 7). Wait until the default agent carries the browser deny.
        const body = await res.json().catch(() => null);
        const agents = Array.isArray(body?.data) ? body.data : [];
        const build = agents.find((agent) => agent?.id === "build");
        const activated = agents.length > 0 && build?.permissions?.some((rule) => rule?.action === "browser");
        if (activated) return;
        lastErr = new Error("GET /api/agent ok but location activation incomplete");
      } else {
        lastErr = new Error(`GET /api/agent -> ${res.status}`);
      }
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
  // The pinned upstream is launched from a local Bun checkout (local-channel flags default on), while opencode-rs is a
  // release-channel binary. Hold these Code Mode feature flags off on both sides for release-default comparisons.
  env.OPENCODE_FLAGS = "-codemode_agents,-full_codemode,-opencode_api,-machines,-artifacts,-home_memory,-google_ai_plan,-sqlite_fts";
  // Pin both servers to the same models.dev snapshot; local upstream otherwise refreshes its catalog during tests.
  env.OPENCODE_MODELS_PATH = join(REPO_ROOT, "assets", "models-dev", "snapshot.txt");
  // Freeze the catalog at that snapshot on both sides: live refresh timing is
  // external-world noise (new providers appear mid-run on whichever side
  // refreshes first), not behavior to compare case-by-case.
  env.OPENCODE_DISABLE_MODELS_FETCH = "1";
  env.XDG_DATA_HOME = join(sideDir, ".local", "share");
  env.XDG_CACHE_HOME = join(sideDir, ".cache");
  env.XDG_CONFIG_HOME = join(sideDir, ".config");
  env.XDG_STATE_HOME = join(sideDir, ".local", "state");
  // Phase 8N: the port downloads the pinned opencode-pty daemon binary from
  // npm into the fresh per-side cache on first persistent-terminal use;
  // through the MITM proxy that download fails (503). Point OPENCODE_PTY_BIN
  // at an already-installed pinned binary (or pass it in explicitly) so the
  // persistent-PTY cases compare daemon behaviour rather than the download.
  if (!env.OPENCODE_PTY_BIN && callerEnv.OPENCODE_PTY_BIN) {
    env.OPENCODE_PTY_BIN = callerEnv.OPENCODE_PTY_BIN;
  }
  if (!env.OPENCODE_PTY_BIN && callerEnv.HOME) {
    const ptyRoot = join(callerEnv.HOME, ".cache", "opencode", "bin", "opencode-pty");
    try {
      for (const entry of readdirSync(ptyRoot, { withFileTypes: true })) {
        if (!entry.isDirectory() || !entry.name.startsWith("0.6.0-")) continue;
        const candidate = join(ptyRoot, entry.name, "opencode-pty");
        if (existsSync(candidate)) {
          env.OPENCODE_PTY_BIN = candidate;
          break;
        }
      }
    } catch {
      /* no cached daemon */
    }
  }
  env.NO_PROXY = "127.0.0.1,localhost,::1";
  env.no_proxy = env.NO_PROXY;
  // Stub-IdP OAuth cases (GitLab PKCE): this env override makes a localhost
  // instance legal on both sides (upstream gitlab.ts bundled-app guard,
  // port gitlab.rs equivalent). Pinning also prevents caller-env leakage.
  env.GITLAB_OAUTH_CLIENT_ID = "stub-oauth-client";
  delete env.GITLAB_INSTANCE_URL;
  // MITM proxy for the websearch-success case (see startMitmProxy): started
  // before provisioning so both spawned servers inherit it; unset when the
  // harness reuses preset (pre-running) servers.
  if (mitmPort) {
    const proxy = `http://127.0.0.1:${mitmPort}`;
    env.HTTPS_PROXY = proxy;
    env.https_proxy = proxy;
    env.NODE_EXTRA_CA_CERTS = join(FIXTURES_DIR, "mitm", "ca.pem");
  }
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
  // Keep the two isolated project paths the same length: upstream APIs include
  // path-derived character counts (for example, prompt context usage).
  const upstreamCwd = mkdtempSync(join(tmpdir(), "opencode-differential-cwd-"));
  const portCwd = mkdtempSync(join(tmpdir(), "opencode-differential-cwd-"));
  const upstreamHome = mkdtempSync(join(tmpdir(), "opencode-differential-upstream-"));
  const portHome = mkdtempSync(join(tmpdir(), "opencode-differential-port-"));
  const cleanupDirs = [upstreamCwd, portCwd, upstreamHome, portHome];
  let upstream = null;
  let port = null;
  try {
    const [upstreamPort, portPort] = await Promise.all([freePort(), freePort()]);
    // Prefer a locally built upstream binary (packages/cli dist) when present:
    // running from source needs bun's JSX handling to resolve the TUI's
    // jsxImportSource, which a plain `bun <entry>` does not pick up in v2.6.7.
    const platDir = `cli-${process.platform}-${process.arch}${process.platform === "linux" ? "" : ""}`;
    const builtBinary = join(upstreamRef, "packages", "cli", "dist", platDir, "bin", "opencode");
    const useBuilt = existsSync(builtBinary);
    if (useBuilt) console.log(`differential: upstream binary ${builtBinary}`);
    upstream = useBuilt
      ? spawnServer(
          "upstream",
          builtBinary,
          ["serve", "--hostname", "127.0.0.1", "--port", String(upstreamPort)],
          serverEnv(process.env, upstreamHome),
          upstreamCwd,
        )
      : spawnServer(
          "upstream",
          "bun",
          [join(upstreamRef, "packages", "cli", "src", "index.ts"), "serve", "--hostname", "127.0.0.1", "--port", String(upstreamPort)],
          serverEnv(process.env, upstreamHome),
          upstreamCwd,
        );
    port = spawnServer(
      "port",
      portBinary,
      ["serve", "--hostname", "127.0.0.1", "--port", String(portPort)],
      serverEnv(process.env, portHome),
      portCwd,
    );
    await Promise.all([waitReady(upstream), waitReady(port)]);
    await waitForLocationReady(upstream.baseUrl, upstream.password, upstreamCwd);
    await waitForLocationReady(port.baseUrl, port.password, portCwd);
    console.log(`differential: upstream ready at ${upstream.baseUrl} (temp home ${upstreamHome})`);
    console.log(`differential: port ready at ${port.baseUrl} (temp home ${portHome})`);
    return {
      upstreamCwd,
      portCwd,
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

/** Merge raw WS frames into comparable entries: consecutive text/binary
 * payloads coalesce (chunk boundaries are transport timing, not behavior),
 * a leading-0x00 binary JSON frame becomes a "meta" entry, and text frames
 * carrying JSON objects stay structured "json" entries. */
export function normalizeWsFrames(rawFrames) {
  const entries = [];
  for (const frame of rawFrames) {
    if (frame.kind === "close") {
      entries.push({ kind: "close", code: frame.code ?? null, reason: frame.reason ?? "" });
      continue;
    }
    const data = Buffer.isBuffer(frame.data) ? frame.data : Buffer.from(String(frame.data ?? ""));
    if (frame.kind === "binary" && data[0] === 0) {
      try {
        const parsed = JSON.parse(data.subarray(1).toString("utf8"));
        if (parsed && typeof parsed === "object") {
          entries.push({ kind: "meta", data: parsed });
          continue;
        }
      } catch { /* not a meta frame: fall through to binary */ }
    }
    if (frame.kind === "text") {
      try {
        const parsed = JSON.parse(data.toString("utf8"));
        if (parsed && typeof parsed === "object") {
          entries.push({ kind: "json", data: parsed });
          continue;
        }
      } catch { /* plain text */ }
    }
    const text = data.toString("utf8");
    const last = entries[entries.length - 1];
    if (last && last.kind === frame.kind && typeof last.data === "string") last.data += text;
    else entries.push({ kind: frame.kind, data: text });
  }
  // Replay-vs-live boundary is spawn timing: whether prompt bytes arrive in
  // the attach replay (before the meta frame) or live (after it) varies by
  // side and run. Canonicalize by emitting each meta entry before the plain
  // text/binary entries that precede it, then re-coalesce plain entries.
  const out = [];
  let pendingPlain = [];
  const flushPlain = () => { out.push(...pendingPlain); pendingPlain = []; };
  for (const e of entries) {
    if (e.kind === "meta") {
      // Cursor metadata is independent of the PTY byte stream. Moving it
      // ahead of text must not split one logical stream at a replay/live
      // boundary; keep pending plain payloads coalesced across meta frames.
      out.push(e);
    } else if (e.kind === "text" || e.kind === "binary") {
      const last = pendingPlain[pendingPlain.length - 1];
      if (last && last.kind === e.kind) last.data += e.data;
      else pendingPlain.push(e);
    } else {
      flushPlain();
      out.push(e);
    }
  }
  flushPlain();
  return out;
}

function wsSendFrame(socket, opcode, payload) {
  const mask = randomBytes(4);
  const len = payload.length;
  let header;
  if (len < 126) header = Buffer.from([0x80 | opcode, 0x80 | len]);
  else if (len < 65536) { header = Buffer.alloc(4); header[0] = 0x80 | opcode; header[1] = 0x80 | 126; header.writeUInt16BE(len, 2); }
  else { header = Buffer.alloc(10); header[0] = 0x80 | opcode; header[1] = 0x80 | 127; header.writeBigUInt64BE(BigInt(len), 2); }
  const masked = Buffer.alloc(len);
  for (let i = 0; i < len; i++) masked[i] = payload[i] ^ mask[i % 4];
  socket.write(Buffer.concat([header, mask, masked]));
}

/** Minimal stdlib WebSocket client for `ws` cases: handshake (auth +
 * Origin + directory headers), then collect frames until `untilText`
 * appears in the concatenated payloads (+settle grace), `collectMs`
 * elapses, the peer closes, or `timeoutMs` hits. Optionally sends one
 * text frame (`send`) shortly after connect. */
async function wsExchange(baseUrl, password, locationDir, opts) {
  const url = new URL(opts.path, baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`);
  const key = randomBytes(16).toString("base64");
  const lines = [
    `GET ${url.pathname}${url.search} HTTP/1.1`,
    `Host: ${url.host}`,
    `Origin: http://${url.host}`,
    "Upgrade: websocket",
    "Connection: Upgrade",
    `Sec-WebSocket-Key: ${key}`,
    "Sec-WebSocket-Version: 13",
  ];
  if (password) lines.push(`Authorization: ${basicAuth(password)}`);
  if (locationDir) lines.push(`x-opencode-directory: ${encodeURIComponent(locationDir)}`);
  const socket = netConnect(Number(url.port), url.hostname);
  socket.setNoDelay(true);
  const rawFrames = [];
  let status = 0;
  let buffer = Buffer.alloc(0);
  let handshaken = false;
  let finished = false;
  let fragOpcode = null;
  let fragParts = [];
  let settleTimer = null;
  let collectTimer = null;
  let deadlineTimer = null;
  let sendTimer = null;
  const done = new Promise((resolve) => {
    const finish = () => {
      if (finished) return;
      finished = true;
      for (const t of [settleTimer, collectTimer, deadlineTimer, sendTimer]) if (t) clearTimeout(t);
      resolve();
    };
    const maybeSettle = () => {
      if (!opts.untilText || settleTimer) return;
      const text = rawFrames.map((f) => (Buffer.isBuffer(f.data) ? f.data.toString("utf8") : "")).join("");
      if (text.includes(opts.untilText)) settleTimer = setTimeout(finish, opts.settleMs ?? 600);
    };
    const pushFrame = (opcode, payload, fin) => {
      if (opcode === 9) { try { wsSendFrame(socket, 10, payload); } catch { finish(); } return; }
      if (opcode === 10) return;
      if (opcode === 8) {
        const code = payload.length >= 2 ? payload.readUInt16BE(0) : null;
        rawFrames.push({ kind: "close", data: payload, code, reason: code === null ? "" : payload.subarray(2).toString("utf8") });
        finish();
        return;
      }
      if (opcode === 0) { fragParts.push(payload); }
      else { fragOpcode = opcode; fragParts = [payload]; }
      if (!fin) return;
      const kind = fragOpcode === 2 ? "binary" : "text";
      rawFrames.push({ kind, data: Buffer.concat(fragParts) });
      fragOpcode = null; fragParts = [];
      maybeSettle();
    };
    const drain = () => {
      for (;;) {
        if (buffer.length < 2) return;
        const b0 = buffer[0]; const b1 = buffer[1];
        const fin = (b0 & 0x80) !== 0; const opcode = b0 & 0x0f;
        let len = b1 & 0x7f; let pos = 2;
        if (len === 126) { if (buffer.length < pos + 2) return; len = buffer.readUInt16BE(pos); pos += 2; }
        else if (len === 127) { if (buffer.length < pos + 8) return; len = Number(buffer.readBigUInt64BE(pos)); pos += 8; }
        const masked = (b1 & 0x80) !== 0;
        if (masked) { if (buffer.length < pos + 4) return; pos += 4; }
        if (buffer.length < pos + len) return;
        let payload = buffer.subarray(pos, pos + len);
        if (masked) {
          const maskOff = pos - 4;
          payload = Buffer.from(payload);
          for (let i = 0; i < payload.length; i++) payload[i] ^= buffer[maskOff + (i % 4)];
        }
        buffer = buffer.subarray(pos + len);
        pushFrame(opcode, Buffer.from(payload), fin);
        if (finished) return;
      }
    };
    socket.on("data", (chunk) => {
      if (!handshaken) {
        buffer = Buffer.concat([buffer, chunk]);
        const idx = buffer.indexOf("\r\n\r\n");
        if (idx < 0) return;
        const head = buffer.subarray(0, idx).toString("utf8");
        status = Number(head.split(" ")[1] ?? 0);
        buffer = buffer.subarray(idx + 4);
        handshaken = true;
        if (status !== 101) { finish(); return; }
        if (opts.send !== undefined) {
          sendTimer = setTimeout(() => { try { wsSendFrame(socket, 1, Buffer.from(opts.send, "utf8")); } catch { finish(); } }, opts.sendAfterMs ?? 400);
        }
        collectTimer = setTimeout(finish, opts.untilText ? (opts.timeoutMs ?? 12000) : (opts.collectMs ?? 4000));
        maybeSettle();
        drain();
        return;
      }
      buffer = Buffer.concat([buffer, chunk]);
      drain();
    });
    socket.on("error", () => finish());
    socket.on("close", () => finish());
    deadlineTimer = setTimeout(() => { finish(); }, (opts.timeoutMs ?? 12000) + 5000);
  });
  await new Promise((resolve, reject) => {
    socket.once("connect", () => { socket.write(`${lines.join("\r\n")}\r\n\r\n`); resolve(); });
    socket.once("error", reject);
  });
  await done;
  try { socket.destroy(); } catch { /* already closed */ }
  return { status, frames: normalizeWsFrames(rawFrames) };
}

async function fetchCase(baseUrl, testCase, password, locationDir) {
  if (testCase.ws) {
    const { status, frames } = await wsExchange(baseUrl, password, locationDir, testCase.ws);
    return { status, body: substituteHome({ frames }, testCase._sideHome, testCase._sideCwd, testCase._preserveProjectIds) };
  }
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
  if (testCase.streamTrigger !== undefined) {
    // Mid-stream case: the case request opened an SSE stream; fire the
    // trigger action concurrently, then collect frames. Frame types/order
    // are compared like any other body (volatile fields masked per case).
    const st = testCase.streamTrigger;
    const triggered = (async () => {
      if (st.trigger) {
        await fetchCase(baseUrl, { request: st.trigger, _sideHome: testCase._sideHome, _sideCwd: testCase._sideCwd, _preserveProjectIds: testCase._preserveProjectIds }, password, locationDir);
      }
    })().catch(() => { /* trigger result is observed via the stream */ });
    const frames = await readSseFrames(res, st.frames ?? 2, st.timeoutMs ?? 10000, new Set(st.skipTypes ?? ["models-dev.refreshed", "integration.updated", "provider.updated", "model.updated"]));
    await triggered;
    return { status: res.status, body: substituteHome(frames, testCase._sideHome, testCase._sideCwd, testCase._preserveProjectIds) };
  }
  if (testCase.streamFrames !== undefined) {
    // Streaming case: read until N complete SSE events (or streamMs timeout),
    // then compare the parsed frames like any JSON body.
    const frames = await readSseFrames(res, testCase.streamFrames, testCase.streamMs ?? 10000);
    return { status: res.status, body: substituteHome(frames, testCase._sideHome, testCase._sideCwd, testCase._preserveProjectIds) };
  }
  const text = await res.text();
  let parsed = text;
  try {
    parsed = JSON.parse(text);
  } catch {
    /* non-JSON body: compare as text */
  }
  if (parsed && typeof parsed === "object") {
    parsed = substituteHome(parsed, testCase._sideHome, testCase._sideCwd, testCase._preserveProjectIds);
  }
  return { status: res.status, body: parsed };
}

/** Read up to `count` SSE events from a streaming response, then cancel.
 * `skipTypes` drops frame types emitted asynchronously at server startup
 * (the catalog-refresh cascade: `models-dev.refreshed`, `integration.updated`,
 * `provider.updated`, `model.updated`): their arrival relative to a trigger
 * is a boot-timing race on both sides, so trigger cases collect past them. */
async function readSseFrames(res, count, timeoutMs, skipTypes) {
  if (!res.body) {
    const text = await res.text();
    return text ? [text] : [];
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  const frames = [];
  const deadline = Date.now() + timeoutMs;
  try {
    while (frames.length < count && Date.now() < deadline) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let idx;
      while (frames.length < count && (idx = buffer.indexOf("\n\n")) >= 0) {
        const raw = buffer.slice(0, idx);
        buffer = buffer.slice(idx + 2);
        const frame = parseSseFrame(raw);
        if (frame !== undefined && !(skipTypes && typeof frame === "object" && skipTypes.has(frame.type))) frames.push(frame);
      }
    }
  } finally {
    try { await reader.cancel(); } catch { /* already closed */ }
  }
  return frames;
}

function parseSseFrame(raw) {
  let event;
  const dataLines = [];
  for (const line of raw.split("\n")) {
    if (line.startsWith("event:")) event = line.slice(6).trim();
    else if (line.startsWith("data:")) dataLines.push(line.slice(5).trim());
  }
  if (dataLines.length === 0) return undefined;
  const text = dataLines.join("\n");
  let data;
  try { data = JSON.parse(text); } catch { data = text; }
  return event !== undefined ? { event, data } : data;
}

/** Read a "$.data.id"-style path out of a parsed response (setup captures). */
function getPathValue(value, path) {
  if (typeof path !== "string" || !path.startsWith("$")) return undefined;
  let cur = value;
  const re = /\.([^.[\]]+)|\[(\d+)\]/g;
  let m;
  const rest = path.slice(1);
  while ((m = re.exec(rest)) !== null) {
    if (cur == null) return undefined;
    cur = cur[m[1] !== undefined ? m[1] : m[2]];
  }
  return cur;
}

/** Substitute {{name}} placeholders in strings (setup-templated paths/bodies).
 * A placeholder that is the whole string substitutes the captured value
 * verbatim (object captures round-trip into request bodies, e.g. export→import);
 * placeholders embedded in a longer string substitute their text form. */
function substituteVars(value, vars) {
  if (typeof value === "string") {
    const whole = value.match(/^\{\{(\w+)\}\}$/);
    if (whole && vars[whole[1]] !== undefined) return structuredClone(vars[whole[1]]);
    return value.replace(/\{\{(\w+)\}\}/g, (_, k) => (vars[k] !== undefined ? String(vars[k]) : `{{${k}}}`));
  }
  if (Array.isArray(value)) return value.map((v) => substituteVars(v, vars));
  if (value && typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = substituteVars(v, vars);
    return out;
  }
  return value;
}

// ---------- stub provider (opt-in per case via writeFile config) ----------
// One scripted OpenAI-compatible endpoint shared by both servers: cases point
// their provider config's baseURL at it ({{stubPort}}) so prompts settle
// deterministically instead of depending on live model availability.
// `stubScript` is set from the case's `stub` field before its setup runs.
let stubScript = {};
let stubPort = "";
const stubCaptured = [];
let stubChunksSent = 0;
let mitmPort = "";
const mitmCaptured = [];

function stubChatBody(req) {
  const text = stubScript.content ?? "ok";
  // Tool-call scripts fire only until a tool result comes back; after that
  // the stub answers with text (lets permission/tool flows settle).
  const hasToolResult = (req.messages ?? []).some((m) => m.role === "tool" || m.role === "function");
  const toolCalls = (hasToolResult ? [] : (stubScript.toolCalls ?? [])).map((t, i) => ({
    id: `call_stub_${i}`,
    type: "function",
    function: { name: t.name, arguments: JSON.stringify(t.arguments ?? {}) },
  }));
  if (req.stream) {
    const chunks = [];
    const base = { id: "chatcmpl-stub", object: "chat.completion.chunk", created: 1, model: req.model ?? "m" };
    if (toolCalls.length > 0) {
      chunks.push({ ...base, choices: [{ index: 0, delta: { role: "assistant", tool_calls: toolCalls.map((t, i) => ({ index: i, id: t.id, type: "function", function: t.function })) }, finish_reason: null }] });
      chunks.push({ ...base, choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }] });
    } else {
      chunks.push({ ...base, choices: [{ index: 0, delta: { role: "assistant", content: text }, finish_reason: null }] });
      chunks.push({ ...base, choices: [{ index: 0, delta: {}, finish_reason: "stop" }] });
    }
    return { type: "sse", payload: chunks.map((c) => `data: ${JSON.stringify(c)}\n\n`).join("") + "data: [DONE]\n\n" };
  }
  const message = toolCalls.length > 0
    ? { role: "assistant", content: null, tool_calls: toolCalls }
    : { role: "assistant", content: text };
  return {
    type: "json",
    payload: JSON.stringify({
      id: "chatcmpl-stub", object: "chat.completion", created: 1, model: req.model ?? "m",
      choices: [{ index: 0, message, finish_reason: toolCalls.length > 0 ? "tool_calls" : "stop" }],
      usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
    }),
  };
}

// ---------- MITM proxy (websearch-success case) ----------
// Upstream websearch endpoints are hardcoded with no override surface, so
// the Tavily success path is differential-proven by TLS interception: both
// servers are spawned with HTTPS_PROXY pointing here and NODE_EXTRA_CA_CERTS
// trusting fixtures/mitm/ca.pem (see serverEnv). CONNECT to api.tavily.com
// is terminated with the fixture leaf cert and answered with a fixed result
// set; CONNECT to any other host is tunnelled through untouched so every
// other case keeps its current network behavior. Started before provisioning
// (servers inherit the proxy env at spawn); not started in preset mode.
async function startMitmProxy() {
  const mitmDir = join(FIXTURES_DIR, "mitm");
  const key = readFileSync(join(mitmDir, "server-key.pem"), "utf8");
  const cert = readFileSync(join(mitmDir, "server-cert.pem"), "utf8");
  const secureContext = createSecureContext({ key, cert, ALPNProtocols: ["http/1.1"] });
  // Use a plain HTTP/1.1 server here because `proxy` already wraps the accepted
  // TCP socket in a server-side `TLSSocket` before emitting `"connection"`.
  const tlsServer = createHttpServer(async (req, res) => {
    try {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const raw = Buffer.concat(chunks).toString("utf8");
      let parsed = {};
      try { parsed = JSON.parse(raw || "{}"); } catch { /* keep {} */ }
      mitmCaptured.push({ method: req.method, url: req.url, headers: req.headers, body: parsed });
      if (req.method === "POST" && req.url?.startsWith("/search")) {
        const payload = JSON.stringify({
          results: [
            { title: "Effect", url: "https://effect.website", content: "Effect is a powerful library for building complex applications in TypeScript." },
            { title: "Effect getting started", url: "https://effect.website/docs/getting-started", content: "Overview of Effect and how to get started with it." },
          ],
        });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
        res.end(payload);
        return;
      }
      res.writeHead(404, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "mitm: intercepted path not served" }));
    } catch {
      if (!res.headersSent) res.writeHead(500, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "mitm: internal error" }));
    }
  });
  const proxy = createServer((socket) => {
    let head = Buffer.alloc(0);
    const onData = (chunk) => {
      head = Buffer.concat([head, chunk]);
      const text = head.toString("utf8");
      const lineEnd = text.indexOf("\r\n");
      if (lineEnd < 0) { socket.destroy(); return; }
      socket.off("data", onData);
      const line = text.slice(0, lineEnd);
      const rest = head.subarray(lineEnd + 2);
      const m = /^CONNECT ([^:\s]+):(\d+) HTTP\/1\.[01]$/.exec(line);
      if (!m) {
        socket.write("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        socket.destroy();
        return;
      }
      const host = m[1];
      const port = Number(m[2]);
      if (host === "api.tavily.com" && port === 443) {
        socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (rest.length) socket.unshift(rest);
        const tlsSocket = new TLSSocket(socket, {
          isServer: true,
          secureContext,
          ALPNProtocols: ["http/1.1"],
        });
        tlsServer.emit("connection", tlsSocket);
        return;
      }
      const upstream = netConnect({ host, port }, () => {
        socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        if (rest.length) upstream.write(rest);
        upstream.pipe(socket);
        socket.pipe(upstream);
      });
      upstream.on("error", () => socket.destroy());
      socket.on("error", () => upstream.destroy());
    };
    socket.on("data", onData);
    socket.on("error", () => {});
  });
  await new Promise((resolve) => proxy.listen(0, "127.0.0.1", resolve));
  mitmPort = String(proxy.address().port);
  return proxy;
}

async function startStubProvider() {
  const server = createHttpServer(async (req, res) => {
    try {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const raw = Buffer.concat(chunks).toString("utf8");
      let parsed = {};
      try { parsed = JSON.parse(raw || "{}"); } catch { /* keep {} */ }
      stubCaptured.push({ path: req.url, body: parsed });
      if (stubScript.delayMs) await sleep(stubScript.delayMs);
      if (stubScript.oauthIdp) {
        // Stub IdP for the GitLab PKCE completion case (corpus
        // zz-oauth-gitlab-complete): authorize 302s back to the server's
        // loopback callback; token returns a full credential (refresh_token
        // is schema-required on both sides).
        const u = new URL(req.url, "http://127.0.0.1");
        if (u.pathname === "/oauth/authorize") {
          const redirectUri = u.searchParams.get("redirect_uri");
          if (!redirectUri) {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "missing redirect_uri" }));
            return;
          }
          const loc = `${redirectUri}?code=stub-code-1&state=${encodeURIComponent(u.searchParams.get("state") ?? "")}`;
          res.writeHead(302, { location: loc, "content-length": 0 });
          res.end();
          return;
        }
        if (u.pathname === "/oauth/token") {
          const form = new URLSearchParams(raw);
          const grant = form.get("grant_type");
          if (grant === "authorization_code" || grant === "refresh_token") {
            const payload = JSON.stringify({ access_token: "stub-access-token", refresh_token: "stub-refresh-token", token_type: "Bearer", expires_in: 7200 });
            res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
            res.end(payload);
          } else {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_grant" }));
          }
          return;
        }
        if (u.pathname === "/.well-known/oauth-authorization-server" || u.pathname === "/.well-known/openid-configuration") {
          const issuer = `http://127.0.0.1:${stubPort}`;
          const payload = JSON.stringify({ issuer, authorization_endpoint: `${issuer}/oauth/authorize`, token_endpoint: `${issuer}/oauth/token`, response_types_supported: ["code"], grant_types_supported: ["authorization_code", "refresh_token"], code_challenge_methods_supported: ["S256"] });
          res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
          res.end(payload);
          return;
        }
        // Fast 404: anything else (e.g. upstream's post-login GitLab model
        // discovery fetch) must not fall through to the chat stub below.
        res.writeHead(404, { "content-type": "application/json" });
        res.end(JSON.stringify({ error: "stub: path not served under oauthIdp" }));
        return;
      }
      if (stubScript.video) {
        // Stub OpenRouter video API for zz-video-success. Must run before
        // the /v1/models prefix handler below (it would otherwise swallow
        // /v1/models/user and silently narrow upstream's catalog to {m}).
        const u = new URL(req.url, "http://127.0.0.1");
        if (u.pathname === "/v1/models/user") {
          const payload = JSON.stringify({ data: [{ id: "google/veo-3.1" }] });
          res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
          res.end(payload);
          return;
        }
        if (u.pathname === "/v1/videos" && req.method === "POST") {
          const payload = JSON.stringify({ id: "or-remote-1", status: "pending" });
          res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
          res.end(payload);
          return;
        }
        if (u.pathname === "/v1/videos/or-remote-1" && req.method === "GET") {
          const payload = JSON.stringify({
            id: "or-remote-1", generation_id: "gen-1", status: "completed",
            unsigned_urls: [`http://127.0.0.1:${stubPort}/v1/videos/or-remote-1/content?index=0`],
            usage: { cost: 0, is_byok: false },
          });
          res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
          res.end(payload);
          return;
        }
        if (u.pathname === "/v1/videos/or-remote-1/content") {
          if (req.headers.authorization !== "Bearer or-secret") {
            res.writeHead(401, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: { message: "unauthorized" } }));
            return;
          }
          const bytes = Buffer.from([0, 0, 0, 24, 102, 116, 121, 112, 109, 112, 52, 50, 0, 0, 0, 0, 109, 112, 52, 107, 0, 0, 0, 8, 102, 114, 101, 101, 0, 0, 0, 28, 109, 100, 97, 116, 115, 116, 117, 98, 45, 118, 105, 100, 101, 111, 45, 98, 121, 116, 101, 115]);
          res.writeHead(200, { "content-type": "video/mp4", "content-length": bytes.length });
          res.end(bytes);
          return;
        }
      }
      if (req.url?.startsWith("/.well-known/opencode")) {
        // Wellknown discovery manifest (auth method required for add success).
        const payload = JSON.stringify({ auth: { command: ["echo", "sk-probe-123"], env: "PROBE_KEY" }, config: { theme: "opencode" } });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
        res.end(payload);
        return;
      }
      if (req.url?.startsWith("/v1/models") || req.url?.startsWith("/models")) {
        const payload = JSON.stringify({ object: "list", data: [{ id: "m", object: "model", created: 1, owned_by: "stub" }] });
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(payload) });
        res.end(payload);
        return;
      }
      const out = stubChatBody(parsed);
      if (out.type === "sse" && stubScript.stallMs && parsed.stream) {
        // Staged stream: first chunk now, the rest after `stallMs` — lets a
        // case interrupt deterministically after first token (see
        // waitStubChunks). A client disconnect during the stall is normal.
        res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
        const cut = out.payload.indexOf("\n\n");
        const first = cut >= 0 ? out.payload.slice(0, cut + 2) : out.payload;
        const rest = cut >= 0 ? out.payload.slice(cut + 2) : "";
        res.write(first);
        // Title-generation side requests don't count: cases wait on the
        // main execution stream's first token.
        if (!JSON.stringify(parsed).includes("name conversations")) stubChunksSent++;
        await sleep(stubScript.stallMs);
        if (!res.destroyed && !res.writableEnded) { res.write(rest); res.end(); }
      } else if (out.type === "sse") {
        res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
        res.end(out.payload);
      } else {
        res.writeHead(200, { "content-type": "application/json", "content-length": Buffer.byteLength(out.payload) });
        res.end(out.payload);
      }
    } catch (err) {
      res.writeHead(500, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: { message: String(err?.message ?? err) } }));
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  stubPort = String(server.address().port);
  return server;
}

/** Run a case's setup steps on one side (capturing response values per side),
 * then the case request with {{var}} substitutions applied. */
async function fetchWithSetup(baseUrl, testCase, password, locationDir, home) {
  const side = home && String(home).includes("upstream") ? "upstream" : "port";
  const vars = { cwd: locationDir ?? "", home: home ?? "", stubPort };
  for (const step of testCase.setup ?? []) {
    if (step.waitStubChunks !== undefined) {
      // Wait until the stub has sent N more first-chunks (a token is in
      // flight to the client), then act (e.g. interrupt mid-stream).
      const target = stubChunksSent + step.waitStubChunks;
      const deadline = Date.now() + (step.waitTimeoutMs ?? 15000);
      while (stubChunksSent < target) {
        if (Date.now() > deadline) throw new Error(`setup ${step.name ?? testCase.name}: stub chunks never reached ${target}`);
        await sleep(25);
      }
      continue;
    }
    if (step.waitStubHits !== undefined) {
      // Deterministic mid-flight point: wait until the stub provider has
      // received N more requests (a stream is genuinely in flight), then act.
      const target = stubCaptured.length + step.waitStubHits;
      const deadline = Date.now() + (step.waitTimeoutMs ?? 15000);
      while (stubCaptured.length < target) {
        if (Date.now() > deadline) throw new Error(`setup ${step.name ?? testCase.name}: stub hits never reached ${target}`);
        await sleep(50);
      }
      continue;
    }
    if (step.waitPortFree !== undefined) {
      // Poll until nothing listens on the port (OAuth loopback callbacks bind
      // a fixed port with no fallback on either side; the previous side's
      // listener may still be closing when this side's setup starts).
      const port = Number(step.waitPortFree);
      const deadline = Date.now() + (step.timeoutMs ?? 10000);
      for (;;) {
        const free = await new Promise((resolve) => {
          const sock = netConnect({ host: "127.0.0.1", port });
          sock.once("connect", () => { sock.destroy(); resolve(false); });
          sock.once("error", () => resolve(true));
        });
        if (free) break;
        if (Date.now() > deadline) throw new Error(`setup ${step.name ?? testCase.name} [${side}]: port ${port} never became free`);
        await sleep(100);
      }
      continue;
    }
    if (step.fetchAuthorizeUrl !== undefined) {
      // Drive an OAuth authorize URL directly (no server auth): the stub IdP
      // 302s to the server's loopback callback, which answers only after the
      // token exchange completes — a 200 proves exchange + success page.
      const url = substituteVars(step.fetchAuthorizeUrl, vars);
      const res = await fetch(url, { redirect: "follow", signal: AbortSignal.timeout(step.timeoutMs ?? 15000) });
      await res.text().catch(() => "");
      if (step.expectStatus !== undefined && res.status !== step.expectStatus) {
        throw new Error(`setup ${step.name ?? testCase.name} [${side}]: fetchAuthorizeUrl expected ${step.expectStatus}, got ${res.status}`);
      }
      continue;
    }
    if (step.writeFile) {
      const path = substituteVars(step.writeFile.path, vars);
      const content = substituteVars(step.writeFile.content, vars);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, typeof content === "string" ? content : JSON.stringify(content));
      continue;
    }
    const req = {
      name: step.name ?? testCase.name,
      request: substituteVars(step.request, vars),
      streamFrames: step.streamFrames,
      streamMs: step.streamMs,
    };
    let res;
    if (step.poll) {
      // Poll until the path resolves (async materialization, e.g. a promoted
      // user message) or the deadline passes; captures read the final response.
      const deadline = Date.now() + (step.poll.timeoutMs ?? 10000);
      for (;;) {
        res = await fetchCase(baseUrl, { ...req, _sideHome: home, _sideCwd: locationDir, _preserveProjectIds: true }, password, locationDir);
        const paths = step.poll.paths ?? [step.poll.path];
        const statusOk = step.poll.status === undefined
          || [step.poll.status].flat().includes(res.status);
        const satisfied = statusOk && (step.poll.path === undefined && step.poll.paths === undefined ? true : paths.some((p) => {
          const probe = getPathValue(res.body, p);
          return step.poll.equals !== undefined
            ? probe === step.poll.equals
            : step.poll.min !== undefined
              ? typeof probe === "number" && probe >= step.poll.min
              : probe !== undefined && probe !== null && probe !== "";
        })) && (step.poll.minLength === undefined || (() => {
          const arr = getPathValue(res.body, step.poll.minLength.path);
          return Array.isArray(arr) && arr.length >= step.poll.minLength.min;
        })());
        if (satisfied) break;
        if (Date.now() > deadline) {
          throw new Error(`setup ${step.name ?? testCase.name} [${side}]: poll ${paths.join(" | ")} timed out (status ${res.status}): ${JSON.stringify(res.body)?.slice(0, 300)} stubHits=${stubCaptured.length} stubChunks=${stubChunksSent} lastStub=${JSON.stringify(stubCaptured[stubCaptured.length - 1])?.slice(0, 600)}`);
        }
        await sleep(100);
      }
    } else {
      res = await fetchCase(baseUrl, { ...req, _sideHome: home, _sideCwd: locationDir, _preserveProjectIds: true }, password, locationDir);
      // Phase 8N: a 503 from a setup step with captures (e.g. persistent-PTY
      // daemon still starting: the request never ran) is retried until a
      // 10s deadline instead of failing the case on a cold-start race.
      // A persistent 503 still falls through to the capture check below.
      if (step.capture && res.status === 503) {
        const deadline = Date.now() + 10000;
        while (Date.now() < deadline && res.status === 503) {
          await sleep(250);
          res = await fetchCase(baseUrl, { ...req, _sideHome: home, _sideCwd: locationDir, _preserveProjectIds: true }, password, locationDir);
        }
      }
    }
    for (const [varName, path] of Object.entries(step.capture ?? {})) {
      const v = getPathValue(res.body, path);
      if (v === undefined) {
        throw new Error(`setup ${step.name ?? testCase.name}: capture "${varName}" at ${path} missing (status ${res.status})`);
      }
      vars[varName] = v;
    }
  }
  const finalCase = {
    ...testCase,
    request: testCase.request ? substituteVars(testCase.request, vars) : testCase.request,
    ws: testCase.ws ? substituteVars(testCase.ws, vars) : testCase.ws,
    streamTrigger: testCase.streamTrigger ? substituteVars(testCase.streamTrigger, vars) : testCase.streamTrigger,
  };
  return fetchCase(baseUrl, { ...finalCase, _sideHome: home, _sideCwd: locationDir }, password, locationDir);
}

function substituteHome(value, home, cwd, preserveProjectIds = false) {
  if (typeof value === "string") {
    let out = value;
    if (home) out = out.split(home).join("<HOME>");
    if (cwd) {
      out = out.split(cwd).join("<CWD>");
      if (!preserveProjectIds) {
        const projectId = createHash("sha1").update(`directory:${cwd}`).digest("hex");
        out = out.split(projectId).join("<CWD_PROJECT_ID>");
      }
    }
    return out;
  }
  if (Array.isArray(value)) return value.map((v) => substituteHome(v, home, cwd, preserveProjectIds));
  if (value && typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) out[k] = substituteHome(v, home, cwd, preserveProjectIds);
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
  const fixtureFiles = readdirSync(FIXTURES_DIR).filter((f) => f.endsWith(".json") && !f.startsWith("._")).sort();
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

  // WS frame normalization: chunk coalescing, meta frames, JSON frames.
  {
    const merged = normalizeWsFrames([
      { kind: "binary", data: Buffer.from([0, ...Buffer.from('{"cursor":3}')]) },
      { kind: "text", data: Buffer.from("ab") },
      { kind: "text", data: Buffer.from("cd") },
      { kind: "text", data: Buffer.from('{"type":"attached"}') },
      { kind: "binary", data: Buffer.from("xy") },
      { kind: "binary", data: Buffer.from("z") },
      { kind: "close", data: Buffer.alloc(0), code: 1000, reason: "" },
    ]);
    assert(merged[0].kind === "meta" && merged[0].data.cursor === 3, "WS meta frame not parsed");
    assert(merged[1].kind === "text" && merged[1].data === "abcd", `WS text frames not coalesced: ${JSON.stringify(merged)}`);
    assert(merged[2].kind === "json" && merged[2].data.type === "attached", "WS JSON frame not structured");
    assert(merged[3].kind === "binary" && merged[3].data === "xyz", "WS binary frames not coalesced");
    assert(merged[4].kind === "close" && merged[4].code === 1000, "WS close frame wrong");
  }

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

  const reportUp = "# Report\n\n- opencode version: local\n- install/channel: local\n- Log directory: /tmp/upstream\n- OS: Darwin";
  const reportPort = "# Report\n\n- opencode version: 2.6.3\n- install/channel: latest\n- Log directory: /tmp/port\n- OS: Darwin";
  assert(
    canonicalStringify(normalize(reportUp, ["runtime-metadata"])) === canonicalStringify(normalize(reportPort, ["runtime-metadata"])),
    "runtime-metadata rule did not mask only build/home-specific report lines",
  );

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
        `Set UPSTREAM_REF to a pinned upstream OpenCode v2.6.7 checkout (or pass --upstream-ref=PATH).`,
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
  const selectedNames = process.env.DIFF_CASES?.split(",").map((x) => x.trim()).filter(Boolean);
  const selectedCases = selectedNames?.length ? cases.filter((c) => selectedNames.includes(c.name)) : cases;
  if (selectedNames?.length && selectedCases.length !== selectedNames.length) {
    console.error(`differential: unknown selected case(s): ${selectedNames.filter((n) => !selectedCases.some((c) => c.name === n)).join(', ')}`);
    process.exit(2);
  }
  console.log(`differential: loaded ${selectedCases.length}/${cases.length} corpus case(s) from ${CORPUS_DIR}`);
  // Phase 8R provenance header (cures 8N operator-attested attribution gap):
  // bind binary identity, gate env, and host load into every run log.
  {
    const provBinary = flags["port-binary"] || process.env.PORT_BINARY || DEFAULT_PORT_BINARY;
    let provSha = "unavailable";
    try {
      provSha = createHash("sha256").update(readFileSync(provBinary)).digest("hex");
    } catch { /* missing binary is reported by provisioning below */ }
    console.log(
      `PROVENANCE binary=${provBinary} sha256=${provSha} ` +
      `gate_OPENCODE_E2_EVICT_CATALOG_CACHE=${process.env.OPENCODE_E2_EVICT_CATALOG_CACHE ?? "<unset>"} ` +
      `loadavg=${loadavg().map((n) => n.toFixed(2)).join(",")} at=${new Date().toISOString()}`,
    );
  }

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
  let mitmServer = null;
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
      // MITM must be listening before spawn: both servers inherit
      // HTTPS_PROXY/NODE_EXTRA_CA_CERTS from serverEnv (mitmPort).
      mitmServer = await startMitmProxy();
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

  const stubServer = await startStubProvider();
  let failures = 0;
  try {
    for (const testCase of selectedCases) {
      stubScript = testCase.stub ?? {};
      let upstream;
      let port;
      try {
        upstream = await fetchWithSetup(upstreamBase, testCase, upstreamPassword, provisioned?.upstreamCwd, provisioned?.upstreamHome);
        port = await fetchWithSetup(portBase, testCase, portPassword, provisioned?.portCwd, provisioned?.portHome);
      } catch (err) {
        failures++;
        console.log(`FAIL ${testCase.name}: transport error: ${err.message} mitmHits=${mitmCaptured.length} lastMitm=${JSON.stringify(mitmCaptured[mitmCaptured.length - 1])?.slice(0, 400)}`);
        continue;
      }
    if (testCase.expectStatus !== undefined && (upstream.status !== testCase.expectStatus || port.status !== testCase.expectStatus)) {
      failures++;
      console.log(
        `FAIL ${testCase.name}: expected status ${testCase.expectStatus}, got upstream ${upstream.status} / port ${port.status}`,
      );
      if (process.env.DIFF_VERBOSE === "1") console.log(`STATUS_DETAIL ${testCase.name} upstream=${JSON.stringify(upstream.body).slice(0,8000)} port=${JSON.stringify(port.body).slice(0,8000)} mitm=${JSON.stringify(mitmCaptured.slice(-8)).slice(0,8000)}`);
      continue;
    }
      const result = compareResponses(upstream, port, { normalize: testCase.normalize ?? [] });
      if (result.pass) {
        console.log(`PASS ${testCase.name}`);
      } else {
        failures++;
        const d = result.firstDiff;
        if (Array.isArray(d.upstream) && Array.isArray(d.port) && d.upstream.every((x) => x && typeof x === "object" && "id" in x) && d.port.every((x) => x && typeof x === "object" && "id" in x)) {
          const upIds = new Set(d.upstream.map((x) => x.id));
          const portIds = new Set(d.port.map((x) => x.id));
          console.log(`FAIL ${testCase.name}: first diff at ${d.path} (${d.reason}); missing in port=[${[...upIds].filter((id) => !portIds.has(id)).join(", ")}]; extra in port=[${[...portIds].filter((id) => !upIds.has(id)).join(", ")}]`);
        } else if (typeof d.upstream === "string" && typeof d.port === "string") {
          let i = 0;
          while (i < d.upstream.length && i < d.port.length && d.upstream[i] === d.port[i]) i++;
          console.log(`FAIL ${testCase.name}: first diff at ${d.path} (${d.reason}); text offset=${i}; upstream=${JSON.stringify(d.upstream.slice(Math.max(0, i - 100), i + 180))}; port=${JSON.stringify(d.port.slice(Math.max(0, i - 100), i + 180))}`);
        } else {
          console.log(`FAIL ${testCase.name}: first diff at ${d.path} (${d.reason}) upstream=${JSON.stringify(d.upstream)} port=${JSON.stringify(d.port)}`);
        }
        if (process.env.DIFF_VERBOSE === "1") {
          console.log(`DIFF_DETAIL ${testCase.name} upstream=${JSON.stringify(upstream.body).slice(0,12000)} port=${JSON.stringify(port.body).slice(0,12000)} mitm=${JSON.stringify(mitmCaptured.slice(-4)).slice(0,6000)}`);
        }
      }
    }
  } finally {
    stubServer.close();
    mitmServer?.close();
    if (provisioned) await provisioned.teardownAll();
  }

  if (failures > 0) {
    console.error(`differential: ${failures} case(s) failed`);
    process.exit(1);
  }
  console.log("differential passed");
}

await main();
