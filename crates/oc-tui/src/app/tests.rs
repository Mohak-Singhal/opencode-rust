//! Snapshot-style tests of key screens using ratatui's `TestBackend`.
use crate::api::types::FileDiff;
use crate::keymap::Stroke;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use super::*;

mod more;
mod more2;
mod more3;
pub(super) fn app() -> App {
    let opts = TuiOptions {
        url: "http://127.0.0.1:1".into(),
        directory: "/work/proj".into(),
        version: "2.0.26".into(),
        channel: "test".into(),
        ..Default::default()
    };
    // Match upstream v2.4.2's existing test fixture: prior-layout tests opt out of
    // new-designs and use the retained classic palette; dedicated tests cover the new path.
    let mut cfg = crate::config::Config::from_value(json!({
        "tabs": { "mode": "off" },
        "animations": false,
        "experimental": { "new-designs": false },
        "theme": { "name": "opencode-classic" }
    }));
    cfg.terminal_suspend = true;
    let mut app = App::headless(opts, cfg);
    // Isolate from the user's state files.
    app.history = crate::state::History::default();
    app.stash = crate::state::Stash::default();
    app.models = crate::state::ModelPrefs::default();
    app.pins = crate::state::SessionPins::default();
    app.keyed = crate::state::KeyedStore {
        dir: std::env::temp_dir().join(format!("oc-tui-keyed-{}", crate::util::id_body(false))),
    };
    app.placeholder = 1;
    app.connection = crate::api::sse::ConnStatus::Connected;
    let loc = app.store.location_mut("/work/proj");
    loc.agents = Some(vec![
        AgentInfo {
            id: "build".into(),
            name: "build".into(),
            mode: "primary".into(),
            ..Default::default()
        },
        AgentInfo {
            id: "plan".into(),
            name: "plan".into(),
            mode: "primary".into(),
            ..Default::default()
        },
        AgentInfo {
            id: "explore".into(),
            name: "explore".into(),
            mode: "subagent".into(),
            ..Default::default()
        },
    ]);
    loc.models = Some(vec![ModelInfo {
        id: "claude-sonnet".into(),
        provider_id: "anthropic".into(),
        name: "Claude Sonnet 4.5".into(),
        variants: vec![ModelVariant { id: "high".into() }],
        limit: ModelLimit {
            context: 200000.0,
            output: 8000.0,
        },
        status: "active".into(),
        enabled: true,
        ..Default::default()
    }]);
    loc.providers = Some(vec![ProviderInfo {
        id: "anthropic".into(),
        name: "Anthropic".into(),
        ..Default::default()
    }]);
    app.default_model = Some(ModelRef {
        id: "claude-sonnet".into(),
        provider_id: "anthropic".into(),
        variant: None,
    });
    app
}

pub(super) fn render(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..h)
        .map(|y| {
            let mut line = String::new();
            for x in 0..w {
                line.push_str(buf[(x, y)].symbol());
            }
            line.trim_end().to_string()
        })
        .collect()
}

fn normalize_submit_frame(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| {
            let mut line = line.clone();
            if line.starts_with("     Build · Claude Sonnet 4.5 · ") {
                let separator = " · ";
                let first = line.find(separator).expect("provider separator");
                let second = line[first + separator.len()..]
                    .find(separator)
                    .map(|i| i + first + separator.len())
                    .expect("model separator");
                let third = line[second + separator.len()..]
                    .find(separator)
                    .map(|i| i + second + separator.len())
                    .expect("elapsed separator");
                line.replace_range(second + separator.len()..third, "<elapsed>");
            }
            for marker in ["Writing… (", "Waiting for Claude Sonnet 4.5… ("] {
                if let Some(index) = line.find(marker) {
                    line.truncate(index);
                    line.push_str(marker);
                    line.push_str("<volatile>)");
                    break;
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn contains(lines: &[String], needle: &str) -> bool {
    lines.iter().any(|l| l.contains(needle))
}

pub(super) fn session(app: &mut App) -> String {
    let id = "ses_test".to_string();
    app.store.remember(SessionInfo {
        id: id.clone(),
        title: Some("Fix parser bug".into()),
        agent: Some("build".into()),
        model: Some(ModelRef {
            id: "claude-sonnet".into(),
            provider_id: "anthropic".into(),
            variant: None,
        }),
        location: LocationRef {
            directory: "/work/proj".into(),
            workspace_id: None,
        },
        cost: 0.12,
        ..Default::default()
    });
    let msgs: Vec<Message> = serde_json::from_value(json!([
        {"id":"msg_1","type":"user","text":"Fix the bug in parser.ts","time":{"created":1000},
         "files":[{"name":"src/parser.ts","mime":"text/plain","data":"","source":{"type":"uri","uri":"file:///work/proj/src/parser.ts"}}]},
        {"id":"msg_2","type":"assistant","agent":"build","model":{"id":"claude-sonnet","providerID":"anthropic"},
         "time":{"created":1100,"streamed":1200,"completed":73100},"finish":"stop",
         "tokens":{"input":12000,"output":300,"reasoning":0,"cache":{"read":0,"write":0}},
         "content":[
            {"type":"reasoning","text":"**Inspecting parser**\n\nLooking at it","time":{"created":1100,"completed":3500}},
            {"type":"tool","id":"t1","name":"read","state":{"status":"completed","input":{"path":"/work/proj/src/parser.ts"},"content":[{"type":"text","text":"x"}]},"time":{"created":1200,"completed":1300}},
            {"type":"tool","id":"t2","name":"grep","state":{"status":"completed","input":{"pattern":"parse"},"metadata":{"matches":3},"content":[{"type":"text","text":"x"}]},"time":{"created":1300,"completed":1400}},
            {"type":"tool","id":"t3","name":"bash","state":{"status":"completed","input":{"command":"bun test"},"content":[{"type":"text","text":"3 pass\n0 fail"}]},"time":{"created":1400,"completed":1500}},
            {"type":"tool","id":"t4","name":"edit","state":{"status":"completed","input":{"path":"src/parser.ts"},
              "metadata":{"files":[{"file":"src/parser.ts","status":"modified","additions":1,"deletions":1,"patch":"@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n"}]},
              "content":[{"type":"text","text":"ok"}]},"time":{"created":1500,"completed":1600}},
            {"type":"tool","id":"t5","name":"lint","state":{"status":"completed","input":{"count":2},"content":[{"type":"text","text":"ok"}]},"time":{"created":1600,"completed":1700}},
            {"type":"text","text":"I fixed the **bug**.\n\n- updated parser\n- added test"}
         ]},
        {"id":"msg_3","type":"idle","outcome":"succeeded","time":{"created":73200}}
    ]))
    .unwrap();
    app.store.messages.insert(id.clone(), msgs);
    app.store.loaded.insert(format!("session.message:{id}"));
    app.store.loaded.insert(format!("session.pending:{id}"));
    app.route = Route::Session(id.clone());
    id
}

// ---- v1 → v2 migration badge (upstream component/migration-overlay.tsx) ----
pub(super) fn render_buf(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    term.backend().buffer().clone()
}

fn running(label: &str, n: Option<u64>, d: Option<u64>) -> migration::MigrationStatus {
    let mut progress = json!({ "label": label });
    if let Some(n) = n {
        progress["numerator"] = json!(n);
    }
    if let Some(d) = d {
        progress["denominator"] = json!(d);
    }
    migration::MigrationStatus::parse(&json!({ "status": "running", "progress": progress }))
}

/// Minimal HTTP server answering `GET /api/experimental/migration/v1` with `bodies` in order (the last one
/// repeats). Returns the base URL and the request counter.
async fn migration_server(
    bodies: Vec<&'static str>,
) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                req.starts_with("GET /api/experimental/migration/v1 "),
                "{req}"
            );
            let i = counter.fetch_add(1, Ordering::SeqCst);
            let body = bodies[i.min(bodies.len() - 1)];
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    (url, hits)
}

async fn drive(
    app: &mut App,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppMsg>,
    secs: u64,
) -> Vec<Option<String>> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while let Ok(Some(msg)) = tokio::time::timeout_at(deadline, rx.recv()).await {
        if let AppMsg::Apply(f) = msg {
            f(app);
            seen.push(
                app.migration
                    .as_ref()
                    .map(|(p, _)| migration::badge_text(p)),
            );
        }
    }
    seen
}

fn busy_ev(kind: &str, data: serde_json::Value) -> Event {
    Event {
        id: format!("evt_{}", crate::util::id_body(false)),
        created: 80000,
        kind: kind.into(),
        data,
        ..Default::default()
    }
}

/// A running session whose busy turn started 12.4 s ago.
fn busy_fixture(a: &mut App) -> String {
    let sid = session(a);
    a.on_event(busy_ev(
        "session.execution.started",
        json!({"sessionID": sid}),
    ));
    let now = a.now();
    a.busy.get_mut(&sid).unwrap().started = now - 12_000;
    sid
}

/// The status row, with the elapsed time normalised (a debug-build render can take over a second).
fn busy_row(lines: &[String]) -> String {
    let row = lines
        .iter()
        .find(|l| l.contains("Waiting for") || l.contains("Running shell") || l.contains("Sending"))
        .cloned()
        .unwrap_or_default();
    regex::Regex::new(r"\(1[2-4]s")
        .unwrap()
        .replace(&row, "(12s")
        .to_string()
}

/// Managed-service hooks handing out `url`; counts restarts.
fn managed(url: &str) -> (ServiceHooks, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let endpoint = crate::api::Endpoint {
        url: url.to_string(),
        password: Some("next".into()),
    };
    let e2 = endpoint.clone();
    let hooks = ServiceHooks {
        reconnect: std::sync::Arc::new(move || {
            let e = endpoint.clone();
            Box::pin(async move { Ok(e) })
        }),
        restart: std::sync::Arc::new(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let e = e2.clone();
            Box::pin(async move { Ok(e) })
        }),
    };
    (hooks, calls)
}
