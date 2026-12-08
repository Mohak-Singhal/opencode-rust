import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { test, expect } from "bun:test"
import { runInConfigDirectory } from "./claude-transcript.js"

test("Claude transcript helpers use an isolated config directory for remove and fork", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "opencode-rs-claude-transcript-"))
  const configDir = path.join(root, "account")
  const projectDir = path.join(configDir, "projects", "project")
  const modulePath = path.join(root, "fake-sdk.mjs")
  const environmentBefore = process.env.CLAUDE_CONFIG_DIR
  try {
    await mkdir(projectDir, { recursive: true })
    await writeFile(
      modulePath,
      `
        import { readFile, unlink, writeFile } from "node:fs/promises";
        import path from "node:path";
        const transcript = (id) => path.join(process.env.CLAUDE_CONFIG_DIR, "projects", "project", id + ".json");
        export async function deleteSession(id) { await unlink(transcript(id)); }
        export async function getSessionMessages(id) { return JSON.parse(await readFile(transcript(id), "utf8")); }
        export async function forkSession(id, options) {
          const messages = await getSessionMessages(id);
          const end = messages.findIndex((message) => message.uuid === options.upToMessageId);
          const sessionId = "forked";
          const copied = messages.slice(0, end + 1).map((message) => ({ ...message, uuid: "copy-" + message.uuid }));
          await writeFile(transcript(sessionId), JSON.stringify(copied));
          return { sessionId };
        }
      `,
    )
    await writeFile(path.join(projectDir, "remove-me.json"), "[]")
    await writeFile(
      path.join(projectDir, "source.json"),
      JSON.stringify([
        { uuid: "user-1", type: "user", message: { content: "one" } },
        { uuid: "assistant-1", type: "assistant", message: { content: "two" } },
      ]),
    )

    expect(await runInConfigDirectory(configDir, modulePath, "remove", "remove-me")).toBeNull()
    await expect(readFile(path.join(projectDir, "remove-me.json"))).rejects.toThrow()
    expect(await runInConfigDirectory(configDir, modulePath, "fork", "source", "assistant-1")).toEqual({
      sessionID: "forked",
      messages: { "user-1": "copy-user-1", "assistant-1": "copy-assistant-1" },
    })
    expect(await readFile(path.join(projectDir, "forked.json"), "utf8")).toContain("copy-assistant-1")
    expect(process.env.CLAUDE_CONFIG_DIR).toBe(environmentBefore)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
