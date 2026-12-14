//! Embedded terminal pane over the persistent PTY WebSocket protocol
//! (`src/component/terminal-pane.tsx`, `src/context/session-terminals.tsx`, spec 06 §9.2).

mod keys;
mod manage;
mod palette;
mod pane;
mod protocol;

use super::App;
use tokio::sync::mpsc::UnboundedSender;

pub use keys::encode_key;
pub use palette::{render_screen, terminal_palette};
pub use protocol::valid_message;

/// `interactionFrame`: `[type:u8][cols:u16 BE][rows:u16 BE][payload…]`.
pub fn interaction_frame(cols: u16, rows: u16, data: Option<&[u8]>) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + data.map(|d| d.len()).unwrap_or(0));
    f.push(if data.is_some() { 1 } else { 0 });
    f.extend_from_slice(&cols.to_be_bytes());
    f.extend_from_slice(&rows.to_be_bytes());
    if let Some(d) = data {
        f.extend_from_slice(d);
    }
    f
}

/// State of one attached terminal.
pub struct TermState {
    pub id: String,
    pub parser: vt100::Parser,
    pub failure: Option<String>,
    pub tx: Option<UnboundedSender<Vec<u8>>>,
    pub size: (u16, u16),
    pub attached: bool,
    pub controller: bool,
    pub restored: bool,
    pub exited: bool,
    pub pending: Vec<Vec<u8>>,
}

/// Scrollback lines kept by the embedded terminal's parser.
const SCROLLBACK: usize = 1000;

thread_local! {
    /// Set while a guarded vt100 call runs: its panic is expected and handled, so not printed.
    static QUIET_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` catching a panic, without the default hook printing it over the screen.
fn quiet_unwind(f: impl FnOnce()) -> bool {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET_PANIC.with(|q| q.get()) {
                previous(info);
            }
        }));
    });
    QUIET_PANIC.with(|q| q.set(true));
    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_ok();
    QUIET_PANIC.with(|q| q.set(false));
    ok
}

/// vt100 0.15 panics on some ordinary terminal output (insert mode with wide characters, inverted
/// scroll regions, line insertion and deletion near the bottom, ...). Its parser runs on the UI
/// thread, where a panic would end the whole TUI, so a panicking call resets the screen instead.
fn guarded(parser: &mut vt100::Parser, size: (u16, u16), f: impl FnOnce(&mut vt100::Parser)) {
    if !quiet_unwind(|| f(parser)) {
        tracing::warn!("terminal emulator panicked; screen reset");
        *parser = vt100::Parser::new(size.0.max(1), size.1.max(1), SCROLLBACK);
    }
}

impl TermState {
    /// Feed PTY output to the screen.
    pub fn process(&mut self, data: &[u8]) {
        let size = self.parser.screen().size();
        guarded(&mut self.parser, size, |p| p.process(data));
    }

    /// Resize the screen (`rows`, `cols`; zero is treated as one).
    pub fn set_size(&mut self, rows: u16, cols: u16) {
        let size = (rows.max(1), cols.max(1));
        guarded(&mut self.parser, size, |p| p.set_size(size.0, size.1));
    }

    pub(crate) fn new(id: &str) -> TermState {
        TermState {
            id: id.to_string(),
            parser: vt100::Parser::new(24, 80, SCROLLBACK),
            failure: None,
            tx: None,
            size: (80, 24),
            attached: false,
            controller: false,
            restored: false,
            exited: false,
            pending: Vec::new(),
        }
    }

    fn send(&self, frame: Vec<u8>) {
        if self.attached
            && let Some(tx) = &self.tx
        {
            let _ = tx.send(frame);
        }
    }

    pub fn interact(&mut self) {
        if self.restored {
            self.send(interaction_frame(self.size.0, self.size.1, None));
        }
    }

    pub fn input(&mut self, data: &[u8]) {
        if !self.restored {
            self.pending.push(data.to_vec());
            return;
        }
        self.send(interaction_frame(self.size.0, self.size.1, Some(data)));
    }
}

impl App {}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod live_tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    #[tokio::test]
    async fn attaches_over_websocket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut peek = [0u8; 512];
                let n = sock.peek(&mut peek).await.unwrap();
                let head = String::from_utf8_lossy(&peek[..n]).to_string();
                if head.contains("/connect?") {
                    let got_tx = got_tx.clone();
                    tokio::spawn(async move {
                        let ws = tokio_tungstenite::accept_async(sock).await.unwrap();
                        let (mut sink, mut stream) = ws.split();
                        let attached = r#"{"type":"attached","attachmentID":"a","inputProtocol":1,"info":{"size":{"cols":20,"rows":5}},"role":"controller","generation":1,"replay":{}}"#;
                        sink.send(WsMessage::Text(attached.into())).await.unwrap();
                        sink.send(WsMessage::Binary(b"hello world".to_vec().into()))
                            .await
                            .unwrap();
                        sink.send(WsMessage::Text(
                            r#"{"type":"replay_complete","endOffset":11}"#.into(),
                        ))
                        .await
                        .unwrap();
                        while let Some(Ok(WsMessage::Binary(b))) = stream.next().await {
                            let _ = got_tx.send(b.to_vec());
                        }
                    });
                    continue;
                }
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = if head.contains("/snapshot") {
                    r#"{"data":{"info":{"id":"pty_1","size":{"cols":20,"rows":5},"output":{"head":0,"tail":0}},"text":"","checkpoint":"","cursor":{"x":0,"y":0}}}"#
                } else {
                    r#"{"data":{"ticket":"t","expires_in":60}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let opts = super::super::TuiOptions {
            url: format!("http://{addr}"),
            directory: "/tmp".into(),
            ..Default::default()
        };
        let mut app = App::new(
            opts,
            crate::config::Config::from_value(serde_json::json!({})),
            tx,
        );
        app.attach_terminal("pty_1");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(Some(super::super::AppMsg::Apply(f))) =
                tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
            {
                f(&mut app);
            }
            if app.terminal_states["pty_1"].restored {
                break;
            }
        }
        let st = app.terminal_states.get_mut("pty_1").unwrap();
        assert!(st.attached && st.restored && st.controller);
        assert!(st.parser.screen().contents().contains("hello world"));
        st.size = (20, 5);
        st.input(b"ls\r");
        let first = tokio::time::timeout(std::time::Duration::from_secs(3), got_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, interaction_frame(80, 24, None));
        let second = tokio::time::timeout(std::time::Duration::from_secs(3), got_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, interaction_frame(20, 5, Some(b"ls\r")));
    }
}
