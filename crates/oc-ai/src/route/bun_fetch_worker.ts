// Bun fetch transport worker: NDJSON in on stdin, NDJSON out on stdout.
//
// One request/response pair per line, multiplexed by `id` so concurrent
// requests interleave their chunks:
//
//   in:  {"id":1,"method":"POST","url":"https://…","headers":[["k","v"]],"body_b64":"…"}
//   in:  {"id":1,"abort":true}
//   out: {"id":1,"type":"response","status":200,"headers":[["k","v"]]}
//   out: {"id":1,"type":"chunk","data_b64":"…"}
//   out: {"id":1,"type":"end"}
//   out: {"id":1,"type":"error","message":"…"}

// fetch() must never be buffered by the runtime's stdout handling: every
// message is flushed as its own write.
const send = (value: unknown) => {
  process.stdout.write(JSON.stringify(value) + "\n")
}

const controllers = new Map<number, AbortController>()

async function handle(line: string) {
  let req: any
  try {
    req = JSON.parse(line)
  } catch {
    return
  }
  const id = req?.id
  if (typeof id !== "number") return
  if (req.abort === true) {
    controllers.get(id)?.abort()
    return
  }
  const controller = new AbortController()
  controllers.set(id, controller)
  try {
    const headers = new Headers()
    for (const pair of req.headers ?? []) {
      if (Array.isArray(pair) && pair.length === 2) headers.append(String(pair[0]), String(pair[1]))
    }
    const init: RequestInit = {
      method: req.method ?? "POST",
      headers,
      signal: controller.signal,
      // Bun's fetch follows redirects by default, matching reqwest's default.
      redirect: "follow",
    }
    if (req.body_b64 != null && !["GET", "HEAD"].includes((req.method ?? "POST").toUpperCase())) {
      init.body = Buffer.from(String(req.body_b64), "base64")
    }
    const response = await fetch(String(req.url), init)
    const responseHeaders: [string, string][] = []
    response.headers.forEach((value, key) => responseHeaders.push([key, value]))
    send({ id, type: "response", status: response.status, url: response.url, headers: responseHeaders })
    if (response.body) {
      const reader = response.body.getReader()
      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        if (value && value.length > 0) {
          send({ id, type: "chunk", data_b64: Buffer.from(value).toString("base64") })
        }
      }
    }
    send({ id, type: "end" })
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    send({ id, type: "error", message })
  } finally {
    controllers.delete(id)
  }
}

let buffer = ""
process.stdin.setEncoding("utf8")
process.stdin.on("data", (chunk: string) => {
  buffer += chunk
  for (;;) {
    const at = buffer.indexOf("\n")
    if (at < 0) break
    const line = buffer.slice(0, at)
    buffer = buffer.slice(at + 1)
    if (line.trim().length > 0) void handle(line)
  }
})
process.stdin.on("end", () => process.exit(0))
