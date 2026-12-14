//! `acp/session.test.ts` "a Location shutdown re-adds MCP servers before the next prompt" (v2.4.3 #66631), against a
//! stub server that records `experimental.mcp.add` calls.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicI64;

use parking_lot::Mutex;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;

use super::mcp_config;
use crate::acp::Agent;
use crate::acp::protocol::{Attached, Caps, Conn, Selection};
use crate::client::{Client, Endpoint};

/// Answers every request `204` and records `METHOD path`.
async fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = vec![0u8; 64 * 1024];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let line = head.lines().next().unwrap_or("").to_string();
            log.lock().push(
                line.rsplit_once(' ')
                    .map_or(line.clone(), |(a, _)| a.to_string()),
            );
            let _ = socket
                .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                .await;
        }
    });
    (url, seen)
}

fn agent(url: &str) -> Arc<Agent> {
    Arc::new(Agent {
        conn: Arc::new(Conn {
            out: Mutex::new(std::io::stdout()),
            next_id: AtomicI64::new(0),
            pending: Mutex::new(HashMap::new()),
        }),
        client: Client::new(&Endpoint {
            url: url.into(),
            password: None,
        }),
        caps: Mutex::new(Caps::default()),
        catalogs: tokio::sync::Mutex::new(HashMap::new()),
        sessions: Mutex::new(HashMap::new()),
        mcp: Mutex::new(HashMap::new()),
        turns: Mutex::new(HashMap::new()),
        prompt_requests: Mutex::new(HashMap::new()),
        unprompted: Mutex::new(HashSet::new()),
        backgrounds: Mutex::new(HashMap::new()),
        responded: Mutex::new(HashMap::new()),
    })
}

#[tokio::test]
async fn a_location_shutdown_re_adds_mcp_servers_before_the_next_prompt() {
    let (url, seen) = stub().await;
    let agent = agent(&url);
    let cwd = std::env::temp_dir().display().to_string();
    agent.sessions.lock().insert(
        "ses_1".into(),
        Attached {
            cwd: cwd.clone(),
            selection: Selection::default(),
            scope: Arc::new(watch::channel(false).0),
        },
    );
    let server = json!({"name": "fs", "command": "node", "args": [], "env": []});
    agent.register_mcp("ses_1", &cwd, &[server]).await.unwrap();
    assert_eq!(seen.lock().len(), 1, "{:?}", seen.lock());
    assert!(
        seen.lock()[0].starts_with("PUT /api/experimental/mcp/fs"),
        "{:?}",
        seen.lock()
    );

    // Nothing changed: the next prompt adds nothing.
    agent.restore_mcp("ses_1", &cwd).await.unwrap();
    assert_eq!(seen.lock().len(), 1);

    // Another location's shutdown leaves this session alone.
    agent.location_shutdown(Some("/elsewhere"));
    agent.restore_mcp("ses_1", &cwd).await.unwrap();
    assert_eq!(seen.lock().len(), 1);

    agent.location_shutdown(Some(&cwd));
    agent.restore_mcp("ses_1", &cwd).await.unwrap();
    assert_eq!(seen.lock().len(), 2, "{:?}", seen.lock());
}

#[test]
fn local_and_remote_configs() {
    let local = json!({"name": "fs", "command": "node", "args": ["a.js"], "env": [{"name": "K", "value": "v"}]});
    assert_eq!(
        mcp_config(&local),
        json!({"type": "local", "command": ["node", "a.js"], "environment": {"K": "v"}})
    );
    let remote = json!({"type": "http", "name": "web", "url": "https://x", "headers": [{"name": "A", "value": "b"}]});
    assert_eq!(
        mcp_config(&remote),
        json!({"type": "remote", "url": "https://x", "headers": {"A": "b"}, "oauth": false})
    );
}
