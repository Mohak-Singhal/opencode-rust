import { Worker } from "node:worker_threads"
import { createHash } from "node:crypto"
import { Effect, Schema } from "effect"
import { CodeMode, Extension, Namespace, Tool } from "@opencode/codemode"
import { Host } from "psychoscript/effect"

type ToolDef = {
  path: string
  description: string
  freeform: boolean
  output: unknown | null
  idempotent?: boolean
}

type ToolEntry = { Tool: ToolDef } | { Namespace: { path: string; description?: string | null } }

type Request = {
  req_id?: number
  op?: "execute" | "cell" | "suspend" | "resume" | "drop" | "save" | "restore" | "unload" | "bindings" | "forget"
  session_id?: string
  run_id?: string
  code: string
  timeout_ms: number | null
  bindings: [string, unknown][]
  custom_globals: [string, unknown][]
  extensions: { name: string; globals: [string, unknown][]; modules: [string, string][] }[]
  tools: ToolEntry[]
  max_tool_calls: number | null
  max_output_bytes: number | null
}

type RpcResponse = { id: number; result: Record<string, unknown> }

type SessionEntry = {
  session: any
  store: ReturnType<typeof makeStore> | null
  programs: Map<string, { program: any; promise: Promise<any> | null }>
  consumed: Set<string>
  dropped: Map<string, Set<string>>
}

const sessions = new Map<string, SessionEntry>()

let currentReqId: number | undefined

const fromB64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0))
const toB64 = (b: Uint8Array) => btoa(String.fromCharCode(...b))

const makeStore = () => {
  const staged = new Map<string, Uint8Array>()
  return {
    put: (bytes: Uint8Array) => {
      const hash = rustHashOf(bytes) || hashOf(bytes)
      if (!staged.has(hash)) staged.set(hash, bytes)
      return hash
    },
    get: (hash: string) => {
      const hit = staged.get(hash)
      if (hit) return hit
      // Psychoscript invokes store.get synchronously inside the VM; the
      // async rpc() would hand it a Promise and the fault-in would hang.
      // Use the synchronous Atomics channel (same as extension getters).
      const res: any = rpcSync("store_get", { hash })
      if (res?.ok !== true) throw new Error(res?.error ?? `Missing REPL blob ${hash}.`)
      const bytes = fromB64(res.data)
      staged.set(hash, bytes)
      return bytes
    },
    _staged: staged,
  }
}

const hashOf = (bytes: Uint8Array) => {
  let h1 = 0xdeadbeef, h2 = 0x41c6ce57
  for (let i = 0; i < bytes.length; i++) {
    const ch = bytes[i]
    h1 = Math.imul(h1 ^ ch, 2654435761)
    h2 = Math.imul(h2 ^ ch, 1597334677)
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909)
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909)
  return (h2 >>> 0).toString(16).padStart(8, "0") + (h1 >>> 0).toString(16).padStart(8, "0") + ":" + bytes.length
}

const byteArray = (b: Uint8Array) => Array.from(b)

const rustHashOf = (bytes: Uint8Array): string => {
  // SHA-256 via Bun.CryptoHasher when available; falls back to node crypto.
  return createHash("sha256").update(bytes).digest("hex")
}

const flushStaged = async (store: ReturnType<typeof makeStore>, live: Set<string>) => {
  const entries: any[] = []
  for (const [hash, bytes] of store._staged) {
    // psychoscript keys blobs by SHA-256 hex of the raw bytes; the Rust store
    // also keys by SHA-256 hex, so both agree when Bun's hasher is present.
    const key = rustHashOf(bytes) || hash
    if (live.has(hash) || live.has(key)) entries.push({ hash: key, bytes: byteArray(bytes) })
  }
  if (!entries.length) return
  await rpc("store_put_batch", { entries })
  for (const e of entries) store._staged.delete(e.hash)
}

const bindingInfos = (session: any) =>
  (session.bindings() as any[]).map((b: any) => ({
    name: b.name,
    kind: b.kind,
    sizeHint: b.sizeHint,
    cellId: b.cellId,
    lastCell: b.lastCell,
    loaded: b.loaded,
    storeKey: b.storeKey ?? null,
  }))

const entryFor = (id: string): SessionEntry => {
  let e = sessions.get(id)
  if (!e) {
    e = { session: null, store: null, programs: new Map(), consumed: new Set(), dropped: new Map() }
    sessions.set(id, e)
  }
  return e
}

const suspendedSnapshot = (state: any): boolean => {
  try {
    return (state as any)?.header?.session?.suspended === true
  } catch {
    return false
  }
}

const snapshotContainsRun = (snapshot: any, runID: string): boolean => {
  try {
    // Format 5 (psychoscript 0.16+) carries suspended run ids in the header.
    const runIds = snapshot.header?.session?.runIds
    if (Array.isArray(runIds)) return runIds.includes(runID)
    const records = snapshot.records as any[]
    if (!Array.isArray(records)) return false
    // Upstream dig: root 5 is session.pending, its `cells` array holds one Object per live cell.
    const pendingRef = snapshot.roots?.[5]
    if (Array.isArray(pendingRef) && pendingRef[0] === "r" && typeof pendingRef[1] === "number") {
      const pending = records[pendingRef[1]]
      if (pending?.t === "Map" && Array.isArray(pending.e)) {
        let cellsRef: unknown
        for (let i = 0; i < pending.e.length; i += 2) {
          if (pending.e[i] === "cells") cellsRef = pending.e[i + 1]
        }
        if (Array.isArray(cellsRef) && (cellsRef as any)[0] === "r") {
          const cells = records[(cellsRef as any)[1]]
          if (cells?.t === "Array" && Array.isArray(cells.v)) {
            for (const itemRef of cells.v) {
              if (!Array.isArray(itemRef) || itemRef[0] !== "r") continue
              const item = records[itemRef[1]]
              if (item?.t !== "Object" || !Array.isArray(item.e)) continue
              for (let i = 0; i < item.e.length; i += 2) {
                if (item.e[i] === "runId" && item.e[i + 1] === runID) return true
              }
            }
            // Dig found the cells array but not this run: fall through to the record scan.
          }
        }
      }
    }
    // Fallback for snapshot layouts where the pending root is not at index 5 (pinned
    // psychoscript versions differ): pending cells are the only records carrying a
    // `runId` field, so scan for one naming this run.
    for (const item of records) {
      if (item?.t !== "Object" || !Array.isArray(item.e)) continue
      for (let i = 0; i < item.e.length; i += 2) {
        if (item.e[i] === "runId" && item.e[i + 1] === runID) return true
      }
    }
    return false
  } catch {
    return false
  }
}

const pending = new Map<number, { resolve: (value: RpcResponse) => void; reject: (error: Error) => void }>()
const pendingExtensions = new Map<number, { resolve: (value: Record<string, unknown>) => void; reject: (error: Error) => void }>()
const requestQueue: Request[] = []
let requestWaiter: ((request: Request | null) => void) | null = null
let eofSeen = false
let currentTimeoutMs = 30_000
let nextRpcId = 1
let nextCallId = 1
let calls = 0

const responseCapacity = 8 * 1024 * 1024
const responseBuffer = new SharedArrayBuffer(responseCapacity + 12)
const responseState = new Int32Array(responseBuffer, 0, 3)
const responseBytes = new Uint8Array(responseBuffer, 12)
const readerSource = `
const { parentPort, workerData } = require("node:worker_threads")
const { readSync } = require("node:fs")
const state = new Int32Array(workerData.responseBuffer, 0, 3)
const output = new Uint8Array(workerData.responseBuffer, 12)
const chunk = Buffer.alloc(65536)
let buffered = Buffer.alloc(0)
for (;;) {
  let size
  try { size = readSync(0, chunk, 0, chunk.length, null) }
  catch (error) { parentPort.postMessage({ type: "error", message: String(error) }); break }
  if (size === 0) {
    parentPort.postMessage({ type: "eof" })
    break
  }
  buffered = Buffer.concat([buffered, chunk.subarray(0, size)])
  for (;;) {
    const end = buffered.indexOf(10)
    if (end < 0) break
    const line = buffered.subarray(0, end)
    buffered = buffered.subarray(end + 1)
    const message = JSON.parse(line.toString("utf8"))
    if (typeof message.code === "string") {
      parentPort.postMessage({ type: "request", request: message })
      continue
    }
    if (message.op === "suspend") {
      // fallthrough to SAB/response handling below is WRONG for requests:
      // suspend lines carry code:"" so they hit the branch above. Keep.
    }
    if (message.type === "extension_settled") {
      parentPort.postMessage({ type: "settlement", call_id: message.call_id, result: message.result })
      continue
    }
    if (Atomics.load(state, 0) === message.id) {
      const encoded = Buffer.from(JSON.stringify(message))
      if (encoded.length > output.length) Atomics.store(state, 2, -1)
      else {
        output.set(encoded)
        Atomics.store(state, 2, encoded.length)
      }
      Atomics.store(state, 1, 1)
      Atomics.notify(state, 1)
    } else parentPort.postMessage({ type: "response", response: message })
  }
}
`
const inputReader = new Worker(readerSource, { eval: true, workerData: { responseBuffer } })
inputReader.on("message", (message: { type: string; request?: Request; response?: RpcResponse; message?: string; call_id?: number; result?: Record<string, unknown> }) => {
  if (message.type === "request" && message.request) {
    if (requestWaiter) {
      const resolve = requestWaiter
      requestWaiter = null
      resolve(message.request)
    } else {
      requestQueue.push(message.request)
    }
    return
  }
  if (message.type === "eof") {
    eofSeen = true
    for (const waiter of pending.values()) waiter.reject(new Error("Host connection closed."))
    for (const waiter of pendingExtensions.values()) waiter.reject(new Error("Host connection closed."))
    pending.clear()
    pendingExtensions.clear()
    if (requestWaiter) {
      const resolve = requestWaiter
      requestWaiter = null
      resolve(null)
    }
    return
  }
  if (message.type === "error") {
    eofSeen = true
    for (const waiter of pending.values()) waiter.reject(new Error(message.message ?? "Host connection closed."))
    for (const waiter of pendingExtensions.values()) waiter.reject(new Error(message.message ?? "Host connection closed."))
    pending.clear()
    pendingExtensions.clear()
    if (requestWaiter) {
      const resolve = requestWaiter
      requestWaiter = null
      resolve(null)
    }
    return
  }
  if (message.type === "settlement") {
    const waiter = pendingExtensions.get(message.call_id ?? 0)
    if (!waiter || !message.result) return
    pendingExtensions.delete(message.call_id ?? 0)
    waiter.resolve(message.result)
    return
  }
  const response = message.response
  if (!response) return
  const waiter = pending.get(response.id)
  if (!waiter) return
  pending.delete(response.id)
  waiter.resolve(response)
})

const nextRequest = (): Promise<Request | null> => {
  const queued = requestQueue.shift()
  if (queued) return Promise.resolve(queued)
  if (eofSeen) return Promise.resolve(null)
  return new Promise((resolve) => {
    requestWaiter = resolve
  })
}

const rpc = (method: string, payload: Record<string, unknown>): Promise<Record<string, unknown>> => {
  const id = nextRpcId++
  return new Promise((resolve, reject) => {
    pending.set(id, {
      resolve: (message) => resolve(message.result),
      reject,
    })
    writeLine({ type: "rpc", id, method, payload })
  })
}

const rpcSync = (method: string, payload: Record<string, unknown>): Record<string, unknown> => {
  const id = nextRpcId++
  Atomics.store(responseState, 0, id)
  Atomics.store(responseState, 1, 0)
  Atomics.store(responseState, 2, 0)
  writeLine({ type: "rpc", id, method, payload })
  const wait = Atomics.wait(responseState, 1, 0, currentTimeoutMs)
  Atomics.store(responseState, 0, 0)
  if (wait === "timed-out") throw new Error("Host call timed out.")
  const length = Atomics.load(responseState, 2)
  if (length < 0) throw new Error("Host response exceeded the worker limit.")
  const response = JSON.parse(new TextDecoder().decode(responseBytes.subarray(0, length))) as RpcResponse
  return response.result
}

type HostFunctionMeta = { id: number; extension: string; name: string }
let hostFunctionIds = new WeakMap<Function, HostFunctionMeta>()

const STREAMING_RESPONSE_KEYS = [
  "url",
  "status",
  "statusText",
  "ok",
  "headers",
  "redirected",
  "body",
  "bodyUsed",
  "text",
  "json",
  "bytes",
  "arrayBuffer",
]

const responseBodyUsedDescriptor = Object.getOwnPropertyDescriptor(Response.prototype, "bodyUsed")

const wrapStreamingResponse = (resp: Response, url: string, redirected: boolean) => {
  let disturbed = false
  Object.defineProperty(resp, "url", { value: url, configurable: true })
  const body = resp.body
  if (body) {
    const origGetReader = body.getReader.bind(body)
    const origValues = body.values.bind(body)
    body.getReader = ((...args: unknown[]) => {
      const reader = (origGetReader as (...a: unknown[]) => ReadableStreamDefaultReader<Uint8Array>)(...args)
      disturbed = true
      return reader
    }) as typeof body.getReader
    body.values = ((...args: unknown[]) => {
      const iterator = (origValues as (...a: unknown[]) => AsyncIterableIterator<Uint8Array>)(...args)
      disturbed = true
      return iterator
    }) as typeof body.values
  }
  Object.defineProperty(resp, "bodyUsed", {
    get: () => disturbed || Boolean(responseBodyUsedDescriptor?.get?.call(resp)),
    configurable: true,
  })
  for (const key of ["text", "json", "bytes", "arrayBuffer"] as const) {
    const orig = (resp[key] as () => Promise<unknown>).bind(resp)
    ;(resp as any)[key] = async () => {
      if (disturbed) throw new TypeError("Body already used")
      return orig()
    }
  }
  const origClone = resp.clone.bind(resp)
  resp.clone = () => {
    if (disturbed) throw new TypeError("Body is disturbed or locked")
    return wrapStreamingResponse(origClone(), url, redirected).response
  }
  return new Extension.StreamingResponse(resp, redirected)
}

const tryDecodeStreamingResponse = (data: [any, any][], extension: string, name: string): Extension.StreamingResponse | null => {
  const entries = new Map<string, any>()
  for (const [keyInfo, item] of data) {
    if (keyInfo?.symbol !== true && typeof keyInfo?.key === "string") {
      entries.set(keyInfo.key, item)
    }
  }
  if (!STREAMING_RESPONSE_KEYS.every((key) => entries.has(key))) return null
  const status = entries.get("status")
  if (typeof status !== "number" || status < 200 || status > 599) return null
  const url = typeof entries.get("url") === "string" ? entries.get("url") : ""
  const statusText = typeof entries.get("statusText") === "string" ? entries.get("statusText") : ""
  const redirected = entries.get("redirected") === true
  const headers = decodeHostValue(entries.get("headers"), extension, `${name}.headers`) as Headers
  const rawBody = entries.get("body")
  let webBody: ReadableStream<Uint8Array> | null = null
  if (rawBody !== null) {
    const hostBody = decodeHostValue(rawBody, extension, `${name}.body`) as {
      getReader: () => {
        read: () => Promise<{ value?: Uint8Array; done: boolean }>
        cancel: (reason?: unknown) => Promise<unknown>
        releaseLock: () => void
      }
      cancel: (reason?: unknown) => Promise<unknown>
    }
    let hostReader: ReturnType<typeof hostBody.getReader> | null = null
    let closed = false
    webBody = new ReadableStream<Uint8Array>({
      async pull(controller) {
        if (closed) return
        try {
          if (!hostReader) hostReader = hostBody.getReader()
          const chunk = await hostReader.read()
          if (chunk.done) {
            closed = true
            try { hostReader.releaseLock() } catch {}
            controller.close()
          } else {
            controller.enqueue(chunk.value)
          }
        } catch (error) {
          closed = true
          controller.error(error)
        }
      },
      async cancel(reason) {
        closed = true
        if (hostReader) await hostReader.cancel(reason)
        else await hostBody.cancel(reason)
      },
    }, { highWaterMark: 0 })
  }
  const resp = new Response(webBody, { status, statusText, headers })
  return wrapStreamingResponse(resp, url, redirected)
}

const decodeHostValue = (value: any, extension: string, name: string): any => {
  if (Array.isArray(value)) return value.map((item, index) => decodeHostValue(item, extension, `${name}.${index}`))
  if (value === null || typeof value !== "object" || typeof value["$opencode-rs"] !== "string") {
    if (Array.isArray(value)) return value.map((item) => decodeHostValue(item, extension, name))
    if (value && typeof value === "object") {
      const output: Record<string, unknown> = {}
      for (const [key, item] of Object.entries(value)) {
        if (item && typeof item === "object" && (item as any)["$opencode-rs"] === "getter_throws") {
          Object.defineProperty(output, key, {
            enumerable: true,
            configurable: true,
            get: () => { throw decodeHostValue((item as any).value, extension, `${name}.${key}`) },
          })
        } else output[key] = decodeHostValue(item, extension, `${name}.${key}`)
      }
      return output
    }
    return value
  }
  const data = value.value
  switch (value["$opencode-rs"]) {
    case "undefined": return undefined
    case "number": return Number(data)
    case "sparse_array": {
      const output = new Array(data.length)
      for (const [index, item] of data.entries) output[index] = decodeHostValue(item, extension, name)
      return output
    }
    case "date": return new Date(data)
    case "regexp": return new RegExp(data.source, data.flags)
    case "url": return new URL(data)
    case "search_params": return new URLSearchParams(data)
    case "headers": return new Headers(data)
    case "map": return new Map(data.map(([key, item]: [unknown, unknown]) => [decodeHostValue(key, extension, name), decodeHostValue(item, extension, name)]))
    case "set": return new Set(data.map((item: unknown) => decodeHostValue(item, extension, name)))
    case "bytes": return new Uint8Array(data)
    case "buffer": return Buffer.from(data)
    case "error": {
      const ErrorType = typeof globalThis[data.name] === "function" && globalThis[data.name].prototype instanceof Error
        ? globalThis[data.name] as ErrorConstructor
        : Error
      const error = new ErrorType(data.message, data.cause === null ? undefined : { cause: decodeHostValue(data.cause, extension, name) })
      if (data.name && error.name !== data.name) error.name = data.name
      for (const [key, item] of data.fields ?? []) Object.defineProperty(error, key, { value: decodeHostValue(item, extension, `${name}.${key}`), enumerable: true, configurable: true, writable: true })
      return error
    }
    case "host_function": {
      const meta = { id: data.id as number, extension, name }
      const fn = (...args: unknown[]) => {
        const call_id = nextCallId++
        const payload = { call_id, function_id: meta.id, extension: meta.extension, name: meta.name, args: args.map(encodeProgramValue) }
        if (data.asynchronous) {
          return rpc("extension_execute", payload).then((result) => extensionResult(result, extension, name))
        }
        const result = rpcSync("extension_execute", payload)
        if (result.pending === true) {
          return new Promise<Record<string, unknown>>((resolve, reject) => pendingExtensions.set(call_id, { resolve, reject }))
            .then((settled) => extensionResult(settled, extension, name))
        }
        return extensionResult(result, extension, name)
      }
      Object.defineProperty(fn, "name", { value: data.name })
      Object.defineProperty(fn, "length", { value: data.length })
      for (const [key, item] of data.properties ?? []) {
        Object.defineProperty(fn, key, {
          value: decodeHostValue(item, extension, `${name}.${key}`),
          enumerable: true,
          configurable: true,
          writable: true,
        })
      }
      hostFunctionIds.set(fn, meta)
      return data.asynchronous
        ? Extension.async(data.constructible ? Extension.constructible(fn) : fn)
        : data.constructible ? Extension.constructible(fn) : fn
    }
    case "unrepresentable": return Object.freeze({ description: data })
    case "getter_throws": return decodeHostValue(data, extension, name)
    case "live": {
      const streaming = tryDecodeStreamingResponse(data, extension, name)
      if (streaming) return streaming
      const output: Record<PropertyKey, unknown> = {}
      for (const [keyInfo, item] of data) {
        const key = keyInfo.key as string
        const symbol = keyInfo.symbol === true
        const propertyKey = symbol ? Symbol.asyncIterator : key
        if (item && item["$opencode-rs"] === "host_getter") {
          Object.defineProperty(output, propertyKey, {
            get: () => extensionResult(rpcSync("extension_getter", { getter_id: item.value.id }), extension, `${name}.${key}`),
            enumerable: !symbol,
            configurable: true,
          })
        } else {
          Object.defineProperty(output, propertyKey, { value: decodeHostValue(item, extension, `${name}.${key}`), enumerable: !symbol, configurable: true, writable: true })
        }
      }
      return output
    }
    default: throw new TypeError(`Unknown host value tag '${value["$opencode-rs"]}'.`)
  }
}

const extensionResult = (result: Record<string, unknown>, extension: string, name: string): unknown => {
  if (result.ok !== true) {
    const error = result.error
    if (error && typeof error === "object" && "$opencode-rs" in error) throw decodeHostValue(error, extension, name)
    throw new Error(typeof error === "string" ? error : "Host extension call failed.")
  }
  return decodeHostValue(result.value, extension, name)
}

const encodeProgramValue = (value: any, depth = 0): any => {
  if (depth > 32) throw new TypeError("Host extension argument exceeded the maximum value depth of 32.")
  if (value === undefined) return { "$opencode-rs": "undefined", value: null }
  if (typeof value === "function") {
    const meta = hostFunctionIds.get(value)
    return meta ? { "$opencode-rs": "host_function", value: { id: meta.id } } : { "$opencode-rs": "undefined", value: null }
  }
  if (typeof value === "number" && !Number.isFinite(value)) return { "$opencode-rs": "number", value: String(value) }
  if (value === null || typeof value !== "object") return value
  if (value instanceof Date) return { "$opencode-rs": "date", value: value.getTime() }
  if (value instanceof RegExp) return { "$opencode-rs": "regexp", value: { source: value.source, flags: value.flags } }
  if (value instanceof URL) return { "$opencode-rs": "url", value: value.href }
  if (value instanceof URLSearchParams) return { "$opencode-rs": "search_params", value: [...value.entries()] }
  if (value instanceof Headers) return { "$opencode-rs": "headers", value: [...value.entries()] }
  if (value instanceof Map) return { "$opencode-rs": "map", value: [...value.entries()].map(([key, item]) => [encodeProgramValue(key, depth + 1), encodeProgramValue(item, depth + 1)]) }
  if (value instanceof Set) return { "$opencode-rs": "set", value: [...value.values()].map((item) => encodeProgramValue(item, depth + 1)) }
  if (value instanceof Uint8Array) return { "$opencode-rs": value instanceof Buffer ? "buffer" : "bytes", value: [...value] }
  if (value instanceof Error) return { "$opencode-rs": "error", value: { name: value.name, message: value.message, cause: "cause" in value ? encodeProgramValue((value as Error & { cause?: unknown }).cause, depth + 1) : null, fields: Object.keys(value).map((key) => [key, encodeProgramValue((value as any)[key], depth + 1)]) } }
  if (Array.isArray(value)) return value.map((item) => encodeProgramValue(item, depth + 1))
  return Object.fromEntries(Object.keys(value).map((key) => [key, encodeProgramValue(value[key], depth + 1)]))
}

type Tree = { children: Map<string, Tree>; tool?: ToolDef; description?: string }

const child = (tree: Tree, name: string): Tree => {
  let value = tree.children.get(name)
  if (!value) {
    value = { children: new Map() }
    tree.children.set(name, value)
  }
  return value
}

const buildTools = (request: Request) => {
  const root: Tree = { children: new Map() }
  for (const entry of request.tools) {
    if ("Tool" in entry) {
      const tool = entry.Tool
      const parts = tool.path.split(".")
      let node = root
      for (const part of parts) node = child(node, part)
      node.tool = tool
    } else {
      const namespace = entry.Namespace
      let node = root
      for (const part of namespace.path.split(".")) node = child(node, part)
      node.description = namespace.description ?? undefined
    }
  }

  const toolObject = (node: Tree): Record<string, unknown> => {
    const result: Record<string, unknown> = {}
    for (const [name, value] of node.children) result[name] = materialize(value)
    return result
  }

  const materialize = (node: Tree): unknown => {
    if (node.tool) {
      const def = node.tool
      const input = def.freeform ? Schema.String : Schema.Json
      const execute = (value: unknown) => {
        if (request.max_tool_calls !== null && calls >= request.max_tool_calls) {
          return Effect.fail(Host.fail("ToolCallLimitExceeded", `Execution exceeded its tool-call limit of ${request.max_tool_calls}.`))
        }
        const call_id = nextCallId++
        calls++
        const undefinedInput = value === undefined
        return Effect.tryPromise({
          try: async () => {
            const result = await rpc("tool_execute", {
              call_id,
              name: def.path,
              input: undefinedInput ? null : value,
              undefined: undefinedInput,
            })
            if (result.ok !== true) {
              throw Host.fail(
                typeof result.kind === "string" ? result.kind : "ToolFailure",
                typeof result.error === "string" ? result.error : "Host call failed.",
                Array.isArray(result.suggestions) ? result.suggestions as string[] : undefined,
              )
            }
            return result.has_value === true ? result.value : undefined
          },
          catch: (error) => error,
        })
      }
      // Idempotent tools may be re-admitted after resume (upstream
      // Tool.idempotent): the WHOLE Tool.make({execute}) result must be the
      // wrapper (proven against psychoscript 0.15: passing only its .execute
      // loses the tag and suspend refuses mid-flight calls).
      const made = Tool.make({
        description: def.description,
        input,
        ...(def.output === null ? {} : { output: Schema.Json }),
        freeform: def.freeform,
        execute: def.idempotent === true ? Tool.idempotent(execute as any) : execute,
      })
      return made
    }
    const tools = toolObject(node)
    return node.description === undefined ? tools : Namespace.make({ description: node.description, tools })
  }

  return toolObject(root)
}

const handleRequest = async (request: Request) => {
  const savedReqId = currentReqId
  currentReqId = request.req_id
  const concurrent = (request.op ?? "execute") === "cell" || (request.op ?? "execute") === "resume"
  if (!concurrent) {
    pending.clear()
    pendingExtensions.clear()
    nextRpcId = 1
    nextCallId = 1
    calls = 0
    hostFunctionIds = new WeakMap<Function, HostFunctionMeta>()
  }
  currentTimeoutMs = request.timeout_ms ?? 30_000
  try {
    const tools = buildTools(request)
    const customGlobals = Object.fromEntries(request.custom_globals)
    const extensions = request.extensions.map((extension) => {
      const globals = Object.fromEntries(extension.globals.map(([name, value]) => [
        name,
        decodeHostValue(value, extension.name, name),
      ]))
      return Extension.make({
        name: extension.name,
        globals,
        modules: Object.fromEntries(extension.modules),
      })
    })
    if (Object.keys(customGlobals).length) extensions.push({ name: "opencode-rs-custom", globals: customGlobals } as any)
    const runtime = CodeMode.make({
      tools,
      extensions,
      limits: {
        ...(request.timeout_ms === null ? {} : { timeoutMs: request.timeout_ms }),
        ...(request.max_tool_calls === null ? {} : { maxToolCalls: request.max_tool_calls }),
        ...(request.max_output_bytes === null ? {} : { maxOutputBytes: request.max_output_bytes }),
      },
    })
    const op = request.op ?? "execute"
    if (op === "execute") {
      const outcome = await Effect.runPromise(runtime.execute(request.code, Object.fromEntries(request.bindings)))
      await writeResult({ type: "result", result: outcome })
      return
    }
    const sid = request.session_id ?? ""
    const entry = entryFor(sid)
    if (!entry.store) entry.store = makeStore()
    const store = entry.store
    const ensureSession = async (restoreBytes?: Uint8Array) => {
      if (restoreBytes) {
        entry.session = await Effect.runPromise(
          runtime.experimental.restore(restoreBytes, { store }),
        )
        return entry.session
      }
      if (!entry.session) entry.session = runtime.experimental.session(undefined, { store })
      return entry.session
    }
    if (op === "cell" || op === "bindings" || op === "save" || op === "unload") {
      const session = await ensureSession()
      if (op === "bindings") {
        await writeResult({ type: "result", result: { ok: true, bindings: bindingInfos(session) } })
        return
      }
      if (op === "save") {
        const snap = await Effect.runPromise(session.save())
        const live = new Set<string>((session.bindings() as any[]).map((b: any) => b.storeKey).filter(Boolean))
        await flushStaged(store, live)
        await writeResult({ type: "result", result: { ok: true, snapshot: byteArray(CodeMode.toBytes(snap)), bindings: bindingInfos(session), keys: [...live] } })
        return
      }
      if (op === "unload") {
        const names = (request as any).names as string[] | undefined
        const before = new Set<string>((session.bindings() as any[]).map((b: any) => b.storeKey).filter(Boolean))
        const res: any = await Effect.runPromise(session.unload(names))
        const live = new Set<string>((session.bindings() as any[]).map((b: any) => b.storeKey).filter(Boolean))
        await flushStaged(store, live)
        await writeResult({ type: "result", result: { ok: true, unloaded: res.unloaded, keys: res.keys, bindings: bindingInfos(session) } })
        return
      }
      const program = session.program(request.code, Object.fromEntries(request.bindings), { runId: request.run_id })
      const promise = Effect.runPromise(program.run())
      entry.programs.set(request.run_id ?? "", { program, promise })
      // Do NOT await here: the main loop must stay free to accept a suspend op
      // for this same session while the cell is mid-flight (leaf-1.2.4 demux).
      promise.then(
        async (outcome: any) => {
          entry.programs.delete(request.run_id ?? "")
          // Mirror upstream repl.ts `unloadCold`: after each cell, let
          // psychoscript unload cold binding groups to the store (best
          // effort memory hygiene; failures keep the cell result).
          try {
            await entry.session?.trim()
            if (entry.session && entry.store) {
              const live = new Set<string>(
                (entry.session.bindings() as any[]).map((b: any) => b.storeKey).filter(Boolean),
              )
              await flushStaged(entry.store, live)
            }
          } catch {}
          await writeResult({ type: "result", result: outcome }, request.req_id)
        },
        async (error: any) => {
          entry.programs.delete(request.run_id ?? "")
          const message = error instanceof Error ? error.message : String(error)
          await writeResult(
            { type: "result", result: { ok: false, error: { kind: "ExecutionFailure", message }, toolCalls: [] } },
            request.req_id,
          )
        },
      )
      return
    }
    if (op === "restore") {
      const bytes = fromB64((request as any).snapshot_b64)
      const session = await ensureSession(bytes)
      await writeResult({ type: "result", result: { ok: true, bindings: bindingInfos(session) } })
      return
    }
    if (op === "forget") {
      sessions.delete(sid)
      await writeResult({ type: "result", result: { ok: true } })
      return
    }
    if (op === "suspend") {
      const cell = entry.programs.get(request.run_id ?? "")
      if (!cell) {
        await writeResult({ type: "result", result: { ok: false, error: "no live program for run" } })
        return
      }
      // Capture before suspending: settling the cells deletes them from the map.
      const programIDs = [...entry.programs.keys()]
      const susp: any = await Effect.runPromise(entry.session.suspend())
      const session = entry.session
      const live = new Set<string>((session.bindings() as any[]).map((b: any) => b.storeKey).filter(Boolean))
      await flushStaged(store, live)
      const state = susp.state
      const bytes = CodeMode.toBytes(state)
      const isGroup = programIDs.length > 1 && suspendedSnapshot(state)
      const targets = isGroup
        ? programIDs.filter((id) => snapshotContainsRun(state, id))
        : [request.run_id ?? ""]
      await writeResult({
        type: "result",
        result: {
          ok: true,
          suspended: susp.ok === "suspended",
          snapshot: byteArray(bytes),
          runs: targets,
          bindings: bindingInfos(session),
        },
      })
      return
    }
    if (op === "resume") {
      const bytes = fromB64((request as any).snapshot_b64)
      const stateHash = hashOf(bytes)
      if (entry.consumed.has(stateHash)) {
        // A shared suspended REPL snapshot is consumed once, then its other run programs live in this worker entry.
        // Resume those siblings from the in-memory continuation instead of attempting to decode the same bytes twice.
        const sibling = entry.programs.get(request.run_id ?? "")
        if (!sibling) {
          await writeResult({ type: "result", result: { ok: false, error: `Suspended session snapshot for run ${request.run_id} was already consumed.` } })
          return
        }
        const promise = sibling.promise ?? Effect.runPromise(sibling.program.run())
        sibling.promise = promise
        promise.then(
          async (outcome: any) => {
            const current = entry.programs.get(request.run_id ?? "")
            if (current?.promise === promise) entry.programs.delete(request.run_id ?? "")
            await writeResult({ type: "result", result: outcome }, request.req_id)
          },
          async (error: any) => {
            const current = entry.programs.get(request.run_id ?? "")
            if (current?.promise === promise) entry.programs.delete(request.run_id ?? "")
            const message = error instanceof Error ? error.message : String(error)
            await writeResult({ type: "result", result: { ok: false, error: { kind: "ExecutionFailure", message }, toolCalls: [] } }, request.req_id)
          },
        )
        return
      }
      const resumed: any = await Effect.runPromise(
        runtime.experimental.resume(bytes, { store, runId: request.run_id }),
      )
      entry.session = resumed.session
      const programs: any[] = resumed.programs ?? []
      const remaining = new Map<string, any>()
      for (const p of programs) remaining.set(p.runId, p.program)
      let matched = remaining.get(request.run_id ?? "")
      if (matched) remaining.delete(request.run_id ?? "")
      else if (programs.length === 1) remaining.clear()
      const dropped = entry.dropped.get(stateHash)
      if (dropped) {
        entry.dropped.delete(stateHash)
        for (const id of dropped) remaining.delete(id)
      }
      for (const [id, program] of remaining) {
        entry.programs.set(id, { program, promise: null })
      }
      entry.consumed.add(stateHash)
      const chosen = matched ?? resumed.program
      const promise = Effect.runPromise(chosen.run())
      entry.programs.set(request.run_id ?? "", { program: chosen, promise })
      promise.then(
        async (outcome: any) => {
          const already = entry.programs.get(request.run_id ?? "")
          if (already?.promise === promise) entry.programs.delete(request.run_id ?? "")
          await writeResult({ type: "result", result: outcome }, request.req_id)
        },
        async (error: any) => {
          const already = entry.programs.get(request.run_id ?? "")
          if (already?.promise === promise) entry.programs.delete(request.run_id ?? "")
          const message = error instanceof Error ? error.message : String(error)
          await writeResult(
            { type: "result", result: { ok: false, error: { kind: "ExecutionFailure", message }, toolCalls: [] } },
            request.req_id,
          )
        },
      )
      return
    }
    if (op === "drop") {
      const cell = entry.programs.get(request.run_id ?? "")
      if (cell) {
        entry.programs.delete(request.run_id ?? "")
        try {
          await Effect.runPromise(Effect.forkDetach(cell.program.run().pipe(Effect.ignoreCause), { startImmediately: true }).pipe(Effect.flatMap((f: any) => Effect.interrupt(f))))
        } catch {}
      } else if ((request as any).snapshot_b64) {
        const bytes = fromB64((request as any).snapshot_b64)
        const hash = hashOf(bytes)
        if (!entry.consumed.has(hash)) {
          const set = entry.dropped.get(hash) ?? new Set<string>()
          set.add(request.run_id ?? "")
          entry.dropped.set(hash, set)
        }
      }
      await writeResult({ type: "result", result: { ok: true } })
      return
    }
    await writeResult({ type: "result", result: { ok: false, error: `unknown op ${op}` } })
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    await writeResult({
      type: "result",
      result: {
        ok: false,
        error: { kind: "ExecutionFailure", message },
        toolCalls: [],
      },
    })
  } finally {
    currentReqId = savedReqId
    // NOTE: pending maps are intentionally NOT cleared here when a cell is
    // still in flight (its tool RPCs resolve later); the main loop clears
    // them only between one-shot executes. See leaf-1.2.4 demux.
    if ((request.op ?? "execute") === "execute") {
      pending.clear()
      pendingExtensions.clear()
      currentTimeoutMs = 30_000
      hostFunctionIds = new WeakMap<Function, HostFunctionMeta>()
    }
  }
}

for (;;) {
  const request = await nextRequest()
  if (request === null) break
  const op = request.op ?? "execute"
  if (op === "cell" || op === "resume") {
    // Fire-and-continue: completion is reported later with the same req_id,
    // freeing the loop to demux suspend/drop ops for this session meanwhile.
    void handleRequest(request)
  } else {
    await handleRequest(request)
  }
  if (eofSeen && requestQueue.length === 0) break
}
process.exit(0)

function writeLine(value: unknown) {
  process.stdout.write(encodeLine(value))
}

function writeResult(value: unknown, reqId?: number) {
  const framed =
    reqId !== undefined || currentReqId !== undefined
      ? { ...(value as Record<string, unknown>), req_id: reqId ?? currentReqId }
      : value
  return new Promise<void>((resolve, reject) => {
    process.stdout.write(encodeLine(framed), (error) => error ? reject(error) : resolve())
  })
}

function encodeLine(value: unknown) {
  return `${JSON.stringify(value).replace(/\u2028/g, "\\u2028").replace(/\u2029/g, "\\u2029")}\n`
}
