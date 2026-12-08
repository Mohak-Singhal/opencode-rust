import { pathToFileURL } from "node:url"

export type TranscriptOperation = "fork" | "remove"

/** Run SDK transcript helpers under a session-specific environment without mutating the plugin host's environment. */
export async function runInConfigDirectory(
  configDir: string,
  modulePath: string,
  op: TranscriptOperation,
  sessionID: string,
  messageID?: string,
) {
  const sdkUrl = JSON.stringify(pathToFileURL(modulePath).href)
  const script = `
    const sdk = await import(${sdkUrl});
    const input = JSON.parse(await Bun.stdin.text());
    try {
      if (input.op === "remove") {
        await sdk.deleteSession(input.sessionID);
        console.log(JSON.stringify({ value: null }));
      } else {
        const source = await sdk.getSessionMessages(input.sessionID);
        const end = source.findIndex((message) => message.uuid === input.messageID);
        if (end < 0) { console.log(JSON.stringify({ value: null })); }
        else {
          const fork = await sdk.forkSession(input.sessionID, { upToMessageId: input.messageID });
          try {
            const copied = await sdk.getSessionMessages(fork.sessionId);
            if (copied.length !== end + 1) throw new Error("Claude fork did not preserve the requested history boundary");
            const messages = {};
            for (let i = 0; i < copied.length; i++) {
              const before = source[i], after = copied[i];
              if (before.type !== after.type || JSON.stringify(before.message) !== JSON.stringify(after.message))
                throw new Error("Claude fork changed the copied conversation");
              messages[before.uuid] = after.uuid;
            }
            console.log(JSON.stringify({ value: { sessionID: fork.sessionId, messages } }));
          } catch (error) {
            await sdk.deleteSession(fork.sessionId);
            throw error;
          }
        }
      }
    } catch (error) { console.log(JSON.stringify({ error: String(error?.message ?? error) })); process.exitCode = 1; }
  `
  const child = Bun.spawn([process.execPath, "-e", script], {
    env: { ...process.env, CLAUDE_CONFIG_DIR: configDir },
    stdin: new Blob([JSON.stringify({ op, sessionID, messageID })]),
    stdout: "pipe",
    stderr: "pipe",
  })
  const [exitCode, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ])
  let result: { value?: unknown; error?: string }
  try {
    result = JSON.parse(stdout.trim())
  } catch {
    throw new Error(`Claude session helper failed${stderr.trim() ? `: ${stderr.trim()}` : ` (exit ${exitCode})`}`)
  }
  if (exitCode !== 0 || result.error) throw new Error(result.error ?? stderr.trim() ?? `Claude session helper exited ${exitCode}`)
  return result.value ?? null
}
