// Normalization for the differential harness (Node stdlib only).
//
// Rules are named strings, plus optional JSON-path masks. Examples:
//   ["ids", "timestamps", "durations", "stream-ids", "$.session.id", "$.**.messageID"]
//
// - "ids":        replace values (or substrings) that look like dynamic ids:
//                 UUIDs, ULIDs (26-char Crockford base32), and
//                 opencode-style prefixed ids such as ses_..., msg_..., pty_...
//                 Semantic ids such as "build" are NOT masked by this rule;
//                 use a path mask to mask a specific field regardless of shape.
// - "timestamps": replace ISO-8601 strings anywhere, and numeric values under
//                 time-like keys (createdAt, updated_time, timestamp, *_at, ...).
// - "durations":  replace numeric (or "123ms"-shaped string) values under
//                 duration/elapsed/latency keys.
// - "stream-ids": replace values under stream-id keys, and stream_... substrings.
// - "$.a.b[0]":   mask exactly that path. Segments: literal key, "*" (any one
//                 key/index), "**" (any depth). Masked values become "<masked>".
//
// Key sorting always applies, so canonical JSON is independent of key order.
// Numbers are never rounded or tolerated: 1 and 1.000001 stay different.

const UUID_RE = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const ULID_RE = /\b[0-9A-HJKMNP-TV-Za-hjkmnp-tv-z]{26}\b/g;
// Prefixed ids must contain a digit in the suffix, so plain snake_case words
// (e.g. experimental_session_context_usage) are never mistaken for dynamic ids.
const PREFIXED_ID_RE = /\b[a-z]{2,6}_(?=[A-Za-z0-9_-]*\d)[A-Za-z0-9_-]{8,}\b/g;
// Shell-integration environment records carry the shell's pid
// (`pid=123;cwd=...`), which necessarily differs between the two servers.
const PID_KV_RE = /\bpid=\d+\b/g;
const ISO_TS_RE =
  /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b/g;
const ISO_DATE_RE = /\b\d{4}-\d{2}-\d{2}\b/g;
// ctime-style wall-clock strings (e.g. zsh's "Restored session: Wed Dec  9 21:37:01 IST 2026").
const CTIME_RE = /\b(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) (?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) +\d{1,2} \d{2}:\d{2}:\d{2} \S+ \d{4}\b/g;
const STREAM_ID_RE = /\bstream[-_][A-Za-z0-9_-]+\b/gi;
const DURATION_STRING_RE = /^\d+(?:\.\d+)?(?:ms|s|m|h)?$/;
const RUNTIME_METADATA_RE = /^- (?:opencode version|install\/channel|Log directory): .*$/gm;

const TIMESTAMP_KEY_RE = /(?:^|_)(?:time|date|timestamp|created|updated|expires?|_at$)|(?:At|Time|Date)$|timestamp/i;
const DURATION_KEY_RE = /duration|elapsed|latency|took/i;
const STREAM_ID_KEY_RE = /stream.?id/i;

export const KNOWN_RULES = new Set(["ids", "timestamps", "durations", "stream-ids", "runtime-metadata"]);

/** Parse a "$.a.b[0]" / "$.**.id" mask into tokens; returns null for non-masks. */
export function parsePathMask(rule) {
  if (typeof rule !== "string" || !rule.startsWith("$")) return null;
  const tokens = [];
  // Tokenize: .segment or [index] following the leading $
  const rest = rule.slice(1);
  const re = /\.([^.[\]]+)|\[(\d+|\*)\]/g;
  let m;
  let consumed = "";
  while ((m = re.exec(rest)) !== null) {
    consumed += m[0];
    tokens.push(m[1] !== undefined ? m[1] : m[2]);
  }
  if (consumed !== rest) return null; // malformed mask -> treated as unknown rule
  return tokens;
}

function matchTokens(maskTokens, pathTokens) {
  if (maskTokens.length === 0) return pathTokens.length === 0;
  const [head, ...tail] = maskTokens;
  if (head === "**") {
    // ** matches zero or more path tokens.
    for (let i = 0; i <= pathTokens.length; i++) {
      if (matchTokens(tail, pathTokens.slice(i))) return true;
    }
    return false;
  }
  if (pathTokens.length === 0) return false;
  if (head === "*" || String(pathTokens[0]) === head) {
    return matchTokens(tail, pathTokens.slice(1));
  }
  return false;
}

function maskString(value, rules) {
  let out = value;
  // These report-skill lines are runtime/build/home-specific, not behavioral content.
  if (rules.has("runtime-metadata")) out = out.replace(RUNTIME_METADATA_RE, (line) => line.slice(0, line.indexOf(":") + 1) + " <runtime>");
  if (rules.has("stream-ids")) out = out.replace(STREAM_ID_RE, "<stream-id>");
  if (rules.has("ids")) {
    // Prefixed first, so ses_<ulid-shaped-suffix> is consumed as one id.
    out = out.replace(PREFIXED_ID_RE, "<id>");
    out = out.replace(PID_KV_RE, "pid=<id>");
    out = out.replace(UUID_RE, "<uuid>");
    out = out.replace(ULID_RE, "<ulid>");
  }
  if (rules.has("timestamps")) {
    out = out.replace(ISO_TS_RE, "<timestamp>");
    out = out.replace(ISO_DATE_RE, "<timestamp>");
    out = out.replace(CTIME_RE, "<timestamp>");
  }
  return out;
}

function normalizeValue(value, rules, masks, pathTokens, key) {
  if (masks.some((mask) => matchTokens(mask, pathTokens))) return "<masked>";

  if (Array.isArray(value)) {
    return value.map((item, i) => normalizeValue(item, rules, masks, [...pathTokens, String(i)], undefined));
  }

  if (value !== null && typeof value === "object") {
    const out = {};
    for (const k of Object.keys(value).sort()) {
      out[k] = normalizeValue(value[k], rules, masks, [...pathTokens, k], k);
    }
    return out;
  }

  if (typeof value === "number") {
    if (rules.has("durations") && key !== undefined && DURATION_KEY_RE.test(key)) return "<duration>";
    if (rules.has("timestamps") && key !== undefined && TIMESTAMP_KEY_RE.test(key)) return "<timestamp>";
    return value;
  }

  if (typeof value === "string") {
    if (rules.has("stream-ids") && key !== undefined && STREAM_ID_KEY_RE.test(key)) return "<stream-id>";
    if (
      rules.has("durations") &&
      key !== undefined &&
      DURATION_KEY_RE.test(key) &&
      DURATION_STRING_RE.test(value)
    ) {
      return "<duration>";
    }
    return maskString(value, rules);
  }

  return value; // boolean, null, undefined pass through unchanged
}

/**
 * Normalize a parsed JSON value. `rules` is an array of rule names / path
 * masks, or an object like { normalize: [...] }, or undefined for no rules.
 * Key sorting always applies.
 */
export function normalize(value, rules) {
  const list = Array.isArray(rules) ? rules : (rules?.normalize ?? []);
  const named = new Set();
  const masks = [];
  for (const rule of list) {
    if (KNOWN_RULES.has(rule)) named.add(rule);
    else {
      const mask = parsePathMask(rule);
      if (mask) masks.push(mask);
      // Unknown rule names are ignored here; run.mjs validation warns on them.
    }
  }
  return normalizeValue(value, named, masks, [], undefined);
}

/** Recursively rebuild a value with object keys sorted (arrays keep order). */
export function sortKeysDeep(value) {
  if (Array.isArray(value)) return value.map(sortKeysDeep);
  if (value !== null && typeof value === "object") {
    const out = {};
    for (const k of Object.keys(value).sort()) out[k] = sortKeysDeep(value[k]);
    return out;
  }
  return value;
}

/** Canonical JSON string: stable key order, 2-space indent, trailing newline not included. */
export function canonicalStringify(value) {
  return JSON.stringify(sortKeysDeep(value), null, 2);
}
