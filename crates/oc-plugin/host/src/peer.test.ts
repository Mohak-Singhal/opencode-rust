import { describe, expect, it } from "bun:test"
import { Peer, RemoteError } from "./peer"

describe("Peer request cancellation races", () => {
  it("keeps a remote failure when abort arrives after the response", async () => {
    const writes: any[] = []
    const peer = new Peer((line) => writes.push(JSON.parse(line)))
    const controller = new AbortController()
    const request = peer.request("api", {}, controller.signal)
    const id = writes[0].id
    peer.receive(JSON.stringify({ jsonrpc: "2.0", id, error: { message: "plugin failed", type: "plugin.failure" } }))
    controller.abort(new Error("late cancellation"))
    await expect(request).rejects.toBeInstanceOf(RemoteError)
    await expect(request).rejects.toMatchObject({ message: "plugin failed", type: "plugin.failure" })
    expect(writes.filter((message) => message.method === "$/cancel")).toHaveLength(0)
  })

  it("preserves the exact abort reason and ignores a later response", async () => {
    const writes: any[] = []
    const peer = new Peer((line) => writes.push(JSON.parse(line)))
    const controller = new AbortController()
    const reason = { code: "caller-stopped" }
    const request = peer.request("api", {}, controller.signal)
    const id = writes[0].id
    controller.abort(reason)
    await expect(request).rejects.toBe(reason)
    peer.receive(JSON.stringify({ jsonrpc: "2.0", id, error: { message: "late plugin failure" } }))
    expect(writes.filter((message) => message.method === "$/cancel")).toHaveLength(1)
  })
})
