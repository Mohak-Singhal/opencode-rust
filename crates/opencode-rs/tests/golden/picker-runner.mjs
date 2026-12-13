// Subprocess runner for the picker golden cases: runs upstream's
// selectIntegration (verbatim copy in ./integration-picker.ts) against the
// real process stdio, with stdout rows/columns preset from the environment.
// Writes the JSON result (value / cancel / error) to $PICKER_RESULT on exit.
import { writeFileSync } from "node:fs";
import { selectIntegration } from "./integration-picker.ts";

const testCase = JSON.parse(process.env.PICKER_CASE);
if (process.env.PICKER_ROWS) {
  try { process.stdout.rows = Number(process.env.PICKER_ROWS); } catch {}
}
if (process.env.PICKER_COLS) {
  try { process.stdout.columns = Number(process.env.PICKER_COLS); } catch {}
}
try {
  const value = await selectIntegration(testCase.choices, testCase.kind);
  const out = typeof value === "symbol" ? { cancel: true } : { value: typeof value === "string" ? value : value?.value };
  writeFileSync(process.env.PICKER_RESULT, JSON.stringify(out));
} catch (e) {
  writeFileSync(process.env.PICKER_RESULT, JSON.stringify({ error: String(e && e.message || e) }));
}
