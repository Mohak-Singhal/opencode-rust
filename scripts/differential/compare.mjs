// Comparator for the differential harness (Node stdlib only).
//
// A response is { status: number, body: <parsed JSON or text> }.
// Comparison is: status equality (exact), then deep equality of normalized
// bodies with NO numeric tolerance. The first differing location is reported
// as a JSON path rooted at the body ("$.agents[1].name"), or "$status".

import { normalize } from "./normalize.mjs";

/** Find the first difference between two (already normalized) values. */
export function findFirstDiff(a, b, path = "$") {
  // a===b covers -0/0 equality; Object.is additionally covers NaN.
  if (a === b || Object.is(a, b)) return null;

  const typeOf = (v) => (v === null ? "null" : Array.isArray(v) ? "array" : typeof v);
  const ta = typeOf(a);
  const tb = typeOf(b);
  if (ta !== tb) {
    return { path, reason: `type differs: upstream ${ta} vs port ${tb}`, upstream: a, port: b };
  }

  if (Array.isArray(a)) {
    if (a.length !== b.length) {
      return { path, reason: `array length differs: upstream ${a.length} vs port ${b.length}`, upstream: a, port: b };
    }
    for (let i = 0; i < a.length; i++) {
      const diff = findFirstDiff(a[i], b[i], `${path}[${i}]`);
      if (diff) return diff;
    }
    return null;
  }

  if (ta === "object") {
    // Sorted union of keys: deterministic first diff, and missing keys are
    // reported at the missing key's own path.
    const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])].sort();
    for (const k of keys) {
      const childPath = `${path}.${k}`;
      if (!Object.prototype.hasOwnProperty.call(a, k)) {
        return { path: childPath, reason: "key missing in upstream", upstream: undefined, port: b[k] };
      }
      if (!Object.prototype.hasOwnProperty.call(b, k)) {
        return { path: childPath, reason: "key missing in port", upstream: a[k], port: undefined };
      }
      const diff = findFirstDiff(a[k], b[k], childPath);
      if (diff) return diff;
    }
    return null;
  }

  // Primitives (numbers compared exactly — no tolerance).
  return { path, reason: "value differs", upstream: a, port: b };
}

/**
 * Compare two responses. options.normalize is the rule list applied to both
 * bodies before comparison. Returns { pass, firstDiff } where firstDiff is
 * null on pass, else { path, reason, upstream, port }.
 */
export function compareResponses(upstream, port, options = {}) {
  const rules = options.normalize ?? [];
  if (!upstream || typeof upstream.status !== "number") {
    return { pass: false, firstDiff: { path: "$status", reason: "upstream response has no numeric status", upstream: upstream?.status, port: port?.status } };
  }
  if (!port || typeof port.status !== "number") {
    return { pass: false, firstDiff: { path: "$status", reason: "port response has no numeric status", upstream: upstream.status, port: port?.status } };
  }
  if (upstream.status !== port.status) {
    return {
      pass: false,
      firstDiff: {
        path: "$status",
        reason: `status differs: upstream ${upstream.status} vs port ${port.status}`,
        upstream: upstream.status,
        port: port.status,
      },
    };
  }
  const a = normalize(upstream.body, rules);
  const b = normalize(port.body, rules);
  const diff = findFirstDiff(a, b, "$");
  if (diff) return { pass: false, firstDiff: diff };
  return { pass: true, firstDiff: null };
}
