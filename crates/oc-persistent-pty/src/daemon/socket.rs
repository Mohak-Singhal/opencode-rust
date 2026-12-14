//! The platform socket type and connecting to a daemon's socket path.

#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use super::POLL;

#[cfg(unix)]
pub(super) type Stream = tokio::net::UnixStream;
#[cfg(unix)]
pub(super) async fn connect_socket(path: &str) -> std::io::Result<Stream> {
    tokio::net::UnixStream::connect(path).await
}
/// On Windows the daemon listens on a named pipe (`\\.\pipe\opencode-pty-…`), which is what Node's
/// `net.createConnection({ path })` opens there. Like libuv, a busy pipe is retried for up to 30 s.
#[cfg(windows)]
pub(super) type Stream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(windows)]
pub(super) async fn connect_socket(path: &str) -> std::io::Result<Stream> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                tokio::time::sleep(POLL).await;
            }
            other => return other,
        }
    }
}
#[cfg(not(any(unix, windows)))]
pub(super) type Stream = tokio::io::DuplexStream;
#[cfg(not(any(unix, windows)))]
pub(super) async fn connect_socket(_path: &str) -> std::io::Result<Stream> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Persistent PTYs are unavailable on this platform",
    ))
}
