//! Fuzz-style robustness tests: random, unicode-heavy server events for the session on screen and
//! for other sessions, applied through the SSE path and rendered at several terminal sizes
//! (including tiny ones). Any panic here would kill a TUI process (the event loop runs on the
//! main thread), and since every TUI attached to a server receives the same events, it would kill
//! all of them at once.
//!
//! Longer runs: `OC_TUI_FUZZ_SEEDS=1500 OC_TUI_FUZZ_STEPS=150 [OC_TUI_FUZZ_START=n]`,
//! `OC_TUI_SWEEP_FULL=1`; add `CARGO_PROFILE_DEV_OVERFLOW_CHECKS=false` to match release arithmetic.
use super::*;
use serde_json::json;

use super::tests::{app, render, session};

mod generators;
use generators::*;
mod more;
/// Deterministic xorshift PRNG (no external dependency, reproducible seeds).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const PIECES: &[&str] = &[
    "",
    "a",
    " ",
    "  ",
    "hello world",
    "漢字テスト",
    "全角ＡＢＣ",
    "한국어",
    "👨‍👩‍👧‍👦",
    "🏳️‍🌈",
    "😀",
    "e\u{301}\u{301}\u{301}",
    "\u{200b}",
    "\u{200d}",
    "\u{feff}",
    "\u{202e}rtl",
    "\u{fe0f}",
    "\t",
    "\t\t",
    "\n",
    "\r\n",
    "\r",
    "\n\n\n",
    "\x00",
    "\x07",
    "\x1b[31m",
    "\x1b]0;x\x07",
    "\x1b",
    "\u{7f}",
    "\u{85}",
    "\u{2028}",
    "\u{e000}",
    "**",
    "**bold**",
    "*",
    "_",
    "`",
    "```",
    "```rust\nfn x() {}\n```",
    "```\n",
    "~~~",
    "# ",
    "## heading",
    "> ",
    "> > > > > > > > > >",
    "- ",
    "- [ ] ",
    "1. ",
    "* * *",
    "|a|b|\n|-|-|\n|1|2|",
    "|",
    "[link](http://x)",
    "[",
    "](",
    "<b>",
    "</b>",
    "<!--",
    "\\",
    "$$",
    "@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n",
    "@@ -999999999,0 +0,99999 @@\n",
    "@@",
    "+",
    "-",
    "--- a/x\n+++ b/x\n",
    "*** Begin Patch\n*** Update File: 漢字.rs\n@@\n-a\n+b\n*** End Patch",
    "*** Add File: ",
    "/work/proj/src/main.rs",
    "/",
    "~/",
    "../../..",
    "C:\\x\\y",
    ".",
    "x.",
    ".x",
    "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w/x/y/z.rs",
    "0",
    "-1",
    "NaN",
    "9999999999999999999999",
];

fn text(r: &mut Rng) -> String {
    let n = r.below(6);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(r.pick(PIECES));
    }
    if r.chance(5) {
        let unit = r.pick(PIECES).to_string();
        s.push_str(&unit.repeat(200 + r.below(800)));
    }
    if r.chance(3) {
        s.push_str(&"> ".repeat(300));
    }
    if r.chance(3) {
        s.push_str(&"- ".repeat(300));
        s.push('x');
    }
    if r.chance(3) {
        s.push_str(&"[".repeat(500));
    }
    s
}

fn time(r: &mut Rng) -> i64 {
    *r.pick(&[
        0,
        1,
        1000,
        80_000,
        -1,
        -1_000_000,
        1_700_000_000_000,
        4_000_000_000_000,
        i64::MAX / 4,
        i64::MIN / 4,
    ])
}

fn num(r: &mut Rng) -> Value {
    r.pick(&[
        json!(0),
        json!(1),
        json!(-1),
        json!(2.5),
        json!(1e300),
        json!(-1e300),
        json!(u64::MAX),
        json!(i64::MIN),
        json!(null),
        json!("3"),
    ])
    .clone()
}

fn value(r: &mut Rng, depth: usize) -> Value {
    match r.below(if depth > 3 { 4 } else { 7 }) {
        0 => Value::String(text(r)),
        1 => num(r),
        2 => Value::Bool(r.chance(50)),
        3 => Value::Null,
        4 => Value::Array((0..r.below(4)).map(|_| value(r, depth + 1)).collect()),
        _ => {
            let mut o = serde_json::Map::new();
            for _ in 0..r.below(5) {
                let k = r.pick(KEYS).to_string();
                o.insert(k, value(r, depth + 1));
            }
            Value::Object(o)
        }
    }
}

const KEYS: &[&str] = &[
    "path",
    "filePath",
    "file",
    "command",
    "description",
    "pattern",
    "url",
    "query",
    "agent",
    "subagent_type",
    "id",
    "name",
    "content",
    "patchText",
    "oldString",
    "newString",
    "todos",
    "status",
    "output",
    "metadata",
    "diff",
    "files",
    "patch",
    "additions",
    "deletions",
    "matches",
    "count",
    "questions",
    "question",
    "options",
    "label",
    "text",
    "title",
    "exit",
    "truncated",
    "sessionID",
    "toolCalls",
    "tool",
    "preview",
    "lines",
    "offset",
    "limit",
    "include",
    "results",
    "error",
    "message",
    "before",
    "after",
    "type",
    "header",
    "multiple",
    "answers",
    "priority",
];

fn tool_input(r: &mut Rng) -> Value {
    let mut o = serde_json::Map::new();
    for _ in 0..r.below(6) {
        let k = r.pick(KEYS).to_string();
        let v = if r.chance(60) {
            Value::String(text(r))
        } else {
            value(r, 1)
        };
        o.insert(k, v);
    }
    if r.chance(10) {
        value(r, 0)
    } else {
        Value::Object(o)
    }
}

fn metadata(r: &mut Rng) -> Value {
    let mut o = serde_json::Map::new();
    if r.chance(40) {
        let files: Vec<Value> = (0..r.below(3))
            .map(|_| json!({"file": text(r), "status": r.pick(&["modified","added","deleted","x"]), "additions": num(r), "deletions": num(r), "patch": text(r), "before": text(r), "after": text(r)}))
            .collect();
        o.insert("files".into(), Value::Array(files));
    }
    if r.chance(30) {
        o.insert("diff".into(), Value::String(text(r)));
    }
    if r.chance(30) {
        o.insert("output".into(), Value::String(text(r)));
    }
    if r.chance(20) {
        o.insert("todos".into(), json!([{"content": text(r), "status": r.pick(&["pending","in_progress","completed","cancelled", ""]), "priority": "high"}]));
    }
    if r.chance(20) {
        o.insert(
            "sessionID".into(),
            json!(r.pick(&["ses_child", "ses_other", "ses_test", "ses_missing"])),
        );
    }
    if r.chance(20) {
        o.insert("toolCalls".into(), json!([{"tool": text(r), "status": "running"}, {"tool": text(r), "status": "completed"}]));
    }
    for _ in 0..r.below(3) {
        o.insert(r.pick(KEYS).to_string(), value(r, 1));
    }
    if r.chance(5) {
        value(r, 0)
    } else {
        Value::Object(o)
    }
}

const TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "bash",
    "shell",
    "patch",
    "apply_patch",
    "grep",
    "glob",
    "list",
    "webfetch",
    "websearch",
    "task",
    "subagent",
    "todowrite",
    "todoread",
    "question",
    "skill",
    "execute",
    "codesearch",
    "lsp",
    "mcp_server_tool",
    "",
    "漢字",
];

const SIDS: &[&str] = &[
    "ses_test",
    "ses_test",
    "ses_test",
    "ses_other",
    "ses_child",
    "ses_missing",
];
const MIDS: &[&str] = &["msg_a", "msg_b", "msg_c", "msg_2", "msg_9", ""];
const TIDS: &[&str] = &["t1", "t2", "t3", "t9", ""];

fn content(r: &mut Rng) -> Value {
    let items: Vec<Value> = (0..r.below(3))
        .map(|_| match r.below(3) {
            0 => json!({"type": "text", "text": text(r)}),
            1 => json!({"type": "image", "uri": text(r), "mime": "image/png"}),
            _ => json!({"type": r.pick(&["file", "resource", "x"]), "uri": text(r), "name": text(r), "text": text(r)}),
        })
        .collect();
    Value::Array(items)
}

fn error(r: &mut Rng) -> Value {
    json!({"type": r.pick(&["provider.auth", "x", "", "aborted"]), "message": text(r), "status": num(r)})
}

/// A coherent burst: a step with a streamed text/reasoning part and a tool call that runs and
/// finishes, so render paths for finished tools (diffs, outputs, todos, questions) are reached.
fn scenario(r: &mut Rng) -> Vec<Event> {
    let sid = *r.pick(SIDS);
    let mid = format!("msg_s{}", r.below(4));
    let tid = format!("t_s{}", r.below(4));
    let mk = |kind: &str, mut data: Value, created: i64| {
        data["sessionID"] = json!(sid);
        data["assistantMessageID"] = json!(mid);
        Event {
            id: format!("evt_s{created}"),
            created,
            kind: kind.into(),
            data,
            ..Default::default()
        }
    };
    let t0 = time(r);
    let mut v = vec![mk("session.execution.started", json!({}), t0)];
    v.push(mk("session.step.started", json!({"agent": "build", "model": {"id": "claude-sonnet", "providerID": "anthropic"}, "started": t0}), t0));
    if r.chance(50) {
        v.push(mk("session.reasoning.started", json!({}), t0));
        v.push(mk("session.reasoning.delta", json!({"delta": text(r)}), t0));
        if r.chance(70) {
            v.push(mk(
                "session.reasoning.ended",
                json!({"text": text(r)}),
                time(r),
            ));
        }
    }
    if r.chance(60) {
        v.push(mk("session.text.started", json!({}), t0));
        v.push(mk("session.text.delta", json!({"delta": text(r)}), t0));
        v.push(mk("session.text.delta", json!({"delta": text(r)}), t0));
        if r.chance(70) {
            v.push(mk("session.text.ended", json!({"text": text(r)}), t0));
        }
    }
    for _ in 0..1 + r.below(3) {
        let name = *r.pick(TOOLS);
        v.push(mk(
            "session.tool.input.started",
            json!({"id": tid, "name": name}),
            t0,
        ));
        v.push(mk(
            "session.tool.input.delta",
            json!({"id": tid, "delta": text(r)}),
            t0,
        ));
        if r.chance(85) {
            v.push(mk(
                "session.tool.called",
                json!({"id": tid, "input": tool_input(r), "executed": true}),
                t0,
            ));
            if r.chance(50) {
                v.push(mk(
                    "session.tool.progress",
                    json!({"id": tid, "metadata": metadata(r)}),
                    t0,
                ));
            }
            if r.chance(80) {
                let kind = if r.chance(75) {
                    "session.tool.success"
                } else {
                    "session.tool.failed"
                };
                v.push(mk(kind, json!({"id": tid, "metadata": metadata(r), "content": content(r), "error": error(r)}), time(r)));
            }
        }
    }
    if r.chance(40) {
        v.push(mk("session.step.streamed", json!({}), time(r)));
    }
    if r.chance(60) {
        v.push(mk(
            "session.step.ended",
            json!({"finish": "stop", "tokens": {"input": num(r), "output": num(r)}}),
            time(r),
        ));
    }
    if r.chance(40) {
        v.push(mk(
            r.pick(&[
                "session.execution.succeeded",
                "session.execution.failed",
                "session.execution.interrupted",
            ]),
            json!({"error": error(r)}),
            time(r),
        ));
    }
    v
}

const SIZES: &[(u16, u16)] = &[
    (1, 1),
    (2, 5),
    (20, 3),
    (5, 40),
    (30, 10),
    (44, 14),
    (80, 24),
    (121, 40),
    (200, 50),
];

fn setup(r: &mut Rng) -> App {
    let mut a = app();
    if r.chance(50) {
        a.config.set(
            "tabs",
            Some(json!({"mode": "on", "layout": *r.pick(&["horizontal", "vertical"])})),
        );
    }
    if r.chance(30) {
        a.config.set("animations", Some(json!(true)));
    }
    if r.chance(50) {
        a.config.set(
            "session",
            Some(json!({
                "thinking": *r.pick(&["show", "hide", "auto"]),
                "verbosity": *r.pick(&["low", "medium", "high"]),
                "markdown": *r.pick(&["rendered", "raw"]),
                "grouping": *r.pick(&["auto", "off", "on"]),
                "scrollbar": r.chance(50),
                "tps": r.chance(50),
            })),
        );
    }
    if r.chance(30) {
        a.config.set("diffs", Some(json!({"view": *r.pick(&["auto", "split", "unified"]), "wrap": *r.pick(&["word", "none", "char"])})));
    }
    let sid = session(&mut a);
    a.store.remember(SessionInfo {
        id: "ses_other".into(),
        title: Some(text(r)),
        location: LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        },
        ..Default::default()
    });
    a.store.remember(SessionInfo {
        id: "ses_child".into(),
        parent_id: Some(sid.clone()),
        title: Some(text(r)),
        ..Default::default()
    });
    a.tabs = vec![sid.clone(), "ses_other".into()];
    if r.chance(30) {
        a.views.entry(sid.clone()).or_default().sidebar_open = Some(true);
    }
    if r.chance(15) {
        a.route = Route::Home;
    }
    a
}
