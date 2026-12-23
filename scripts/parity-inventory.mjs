#!/usr/bin/env node

import { existsSync, readFileSync, readdirSync } from "node:fs"

const root = new URL("..", import.meta.url)
const read = (path) => readFileSync(new URL(path, root), "utf8")

const spec = JSON.parse(read("assets/openapi.json"))
const generated = read("crates/oc-server/src/generated.rs")
const auditPath = "docs/upstream/V267_COMPLETE_PARITY_MATRIX.md"

const operations = Object.values(spec.paths).flatMap((item) =>
  ["get", "post", "put", "patch", "delete"].flatMap((method) =>
    item[method]?.operationId ? [item[method].operationId] : [],
  ),
)

const trait = generated.slice(generated.indexOf("pub trait Backend"))
const methods = [...trait.matchAll(/async fn (\w+)\(\s*&self,\s*ctx: &RequestContext/g)].map(
  (match) => match[1],
)

const overrides = new Map()
const stubs = []

const extractBlock = (src, startIdx) => {
  const open = src.indexOf("{", startIdx)
  if (open === -1) return ""
  let depth = 0
  for (let i = open; i < src.length; i++) {
    const ch = src[i]
    if (ch === "{") depth++
    else if (ch === "}") {
      depth--
      if (depth === 0) return src.slice(open, i + 1)
    }
  }
  return src.slice(open)
}

const isStubBody = (body) =>
  /\b(?:todo!|unimplemented!)\s*\(/.test(body) ||
  /ApiError::not_implemented\s*\(/.test(body) ||
  /StatusCode::NOT_IMPLEMENTED/.test(body)

const collectRs = (dir, prefix) => {
  for (const entry of readdirSync(new URL(dir, root), { withFileTypes: true })) {
    const rel = `${prefix}${entry.name}`
    if (entry.isDirectory()) collectRs(`${dir}${entry.name}/`, `${rel}/`)
    else if (entry.name.endsWith(".rs")) {
      const content = read(rel)
      for (const match of content.matchAll(/async fn (\w+)\(/g)) {
        const name = match[1]
        const body = extractBlock(content, match.index)
        overrides.set(name, rel)
        if (methods.includes(name) && isStubBody(body)) {
          stubs.push(`${name} (${rel})`)
        }
      }
    }
  }
}
collectRs("crates/oc-backend/src/", "crates/oc-backend/src/")

const documentedGaps = new Set([])

const missing = methods.filter((method) => !overrides.has(method))
const unaccounted = missing.filter((method) => !documentedGaps.has(method))
const closed = [...documentedGaps].filter((method) => overrides.has(method))

const problems = []
if (operations.length !== 214) problems.push(`expected 214 v2.6.7 operations, measured ${operations.length}`)
if (methods.length !== 213) problems.push(`expected 213 v2.6.7 engine methods, measured ${methods.length}`)
for (const method of unaccounted) problems.push(`${method} has no engine override and is not a documented gap`)
if (spec.paths["/api/experimental/secret"]) problems.push("removed v2.6.7 secret route remains in OpenAPI")
for (const method of closed) problems.push(`${method} is now implemented; drop it from the documented gaps`)
for (const stub of stubs) problems.push(`${stub} appears to be an unimplemented stub`)

if (!existsSync(new URL(auditPath, root))) {
  problems.push(`${auditPath} is missing`)
} else {
  const audit = read(auditPath)
  for (const gap of documentedGaps) {
    if (!audit.includes(gap)) {
      problems.push(`documented gap ${gap} is missing from ${auditPath}`)
    }
  }
}

if (problems.length > 0) {
  for (const problem of problems) console.error(problem)
  process.exit(1)
}

console.log(
  `structural API inventory passed: ${operations.length} v2.6.7 operations; ${methods.length - missing.length}/${methods.length} generated methods have concrete overrides; no not_implemented stubs; removed secret route absent. This is not a behavioral certification.`,
)
