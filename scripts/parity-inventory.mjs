#!/usr/bin/env node
// Measures the shipped HTTP surface against the pinned v2.4.5 OpenAPI document.
//
// The generated backend trait has one method per operation that reaches the engine. An operation is
// implemented when crates/oc-backend overrides that method; the rest answer with the generated
// default, which is an error, so every one of them must be named in PARITY_AUDIT.md as a gap.
// The check fails when the measured set differs from the documented one, so closing a gap (or adding
// a new one) forces the audit to be updated in the same change.

import { readFileSync } from "node:fs"
import { readdirSync } from "node:fs"

const root = new URL("..", import.meta.url)
const read = (path) => readFileSync(new URL(path, root), "utf8")

const spec = JSON.parse(read("assets/openapi.json"))
const generated = read("crates/oc-server/src/generated.rs")

const operations = Object.values(spec.paths).flatMap((item) =>
  ["get", "post", "put", "patch", "delete"].flatMap((method) =>
    item[method]?.operationId ? [item[method].operationId] : [],
  ),
)

const trait = generated.slice(generated.indexOf("pub trait Backend"))
const methods = [...trait.matchAll(/async fn (\w+)\(&self, ctx: &RequestContext/g)].map((match) => match[1])

const overrides = new Set()
for (const file of readdirSync(new URL("crates/oc-backend/src/", root)).filter((name) => name.endsWith(".rs"))) {
  const source = read(`crates/oc-backend/src/${file}`)
  for (const match of source.matchAll(/async fn (\w+)\(/g)) overrides.add(match[1])
}

// Operations the server deliberately answers with the generated error default. The audit documents
// each one with the upstream source that was not ported and the reason.
const documentedGaps = new Set(["experimental_session_context_usage", "experimental_session_context_raw"])

const missing = methods.filter((method) => !overrides.has(method))
const unaccounted = missing.filter((method) => !documentedGaps.has(method))
const closed = [...documentedGaps].filter((method) => overrides.has(method))

const problems = []
if (operations.length !== 207) problems.push(`expected 207 operations, measured ${operations.length}`)
if (methods.length !== 205) problems.push(`expected 205 engine methods, measured ${methods.length}`)
for (const method of unaccounted) problems.push(`${method} has no engine override and is not a documented gap`)
for (const method of closed) problems.push(`${method} is now implemented; drop it from the documented gaps`)

if (problems.length > 0) {
  for (const problem of problems) console.error(problem)
  process.exit(1)
}

console.log(
  `parity inventory passed: ${operations.length} operations, ${methods.length - missing.length} engine methods implemented, ${missing.length} documented gaps`,
)
