//! Starting the service (`service-contender.ts`): contenders racing to register, [`ensure`], and
//! stopping or terminating a running service.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use oc_server::service::{Registration, read_registration};
use parking_lot::Mutex;

use super::config::EnsureOptions;
use super::probe::{State, matches_version, registered};
use super::pty_handoff::{pty_clear, pty_complete, pty_environment, pty_prepare};
use super::{
    ENSURE_LIMIT, MAX_SPAWN_DELAY, POLL, PROBE_TIMEOUT, SPAWN_DELAY, STOP_ATTEMPTS, STOP_POLL,
};
use crate::client::Endpoint;

const STDERR_LIMIT: usize = 8 * 1024;

/// Windows hands every inheritable handle to a new process, so the long-lived server would also keep this command's
/// own stdin, stdout and stderr open (on Unix only the descriptors it is given survive `exec`): a caller reading this
/// command's output to its end, such as a pipe or a script, would wait for the server to exit. Children that are to
/// share them still get them: `Stdio::inherit` hands over inheritable duplicates.
#[cfg(windows)]
fn keep_std_handles_from_children() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: only clears the inherit flag of this process's own standard handles.
        unsafe {
            let handle = GetStdHandle(id);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

struct Contender {
    child: std::process::Child,
    stderr: Arc<Mutex<Vec<u8>>>,
    exit: Option<std::process::ExitStatus>,
    error: Option<String>,
}

impl Contender {
    fn spawn(
        command: &[String],
        env: &IndexMap<String, Option<String>>,
    ) -> Result<Contender, String> {
        let (exe, args) = command.split_first().ok_or("Missing service command")?;
        let mut cmd = std::process::Command::new(exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        for (k, v) in env {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: the `pre_exec` closure runs between fork and exec and only calls `setsid`, which is async-signal-safe,
            // allocates nothing and takes no locks.
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        // Node's `detached: true, windowsHide: true`: its own process group, no console window.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
            keep_std_handles_from_children();
        }
        let mut child = cmd
            .spawn()
            .map_err(|_| "Failed to start server".to_string())?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(mut pipe) = child.stderr.take() {
            let buf = stderr.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let mut b = buf.lock();
                    b.extend_from_slice(&chunk[..n]);
                    if b.len() > STDERR_LIMIT {
                        let cut = b.len() - STDERR_LIMIT;
                        b.drain(..cut);
                    }
                }
            });
        }
        Ok(Contender {
            child,
            stderr,
            exit: None,
            error: None,
        })
    }

    fn finished(&mut self) -> bool {
        if self.error.is_some() || self.exit.is_some() {
            return true;
        }
        match self.child.try_wait() {
            Ok(Some(s)) => {
                // let the reader thread drain the tail
                std::thread::sleep(Duration::from_millis(5));
                self.exit = Some(s);
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.error = Some(format!("Failed to start server: {e}"));
                true
            }
        }
    }

    fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock())
            .trim()
            .to_string()
    }

    fn failure(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        let status = self.exit?;
        let with = |m: String| {
            let s = self.stderr_text();
            if s.is_empty() { m } else { format!("{m}\n{s}") }
        };
        if let Some(code) = status.code() {
            if code != 0 {
                return Some(with(format!("Server process exited with code {code}")));
            }
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                return Some(with(format!(
                    "Server process terminated by {}",
                    signal_name(sig)
                )));
            }
        }
        None
    }
}

#[cfg(unix)]
pub fn signal_name(sig: i32) -> String {
    match sig {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("SIG{sig}"),
    }
    .to_string()
}

struct Pool {
    contenders: Vec<Contender>,
    failure: Option<String>,
    spawn_delay: Duration,
    last_spawn: Option<Instant>,
}

impl Pool {
    fn new() -> Pool {
        Pool {
            contenders: vec![],
            failure: None,
            spawn_delay: SPAWN_DELAY,
            last_spawn: None,
        }
    }
    fn service_answered(&mut self) {
        self.spawn_delay = SPAWN_DELAY;
    }
    fn evict(&mut self, pid: u32) {
        self.contenders
            .retain_mut(|c| !(c.child.id() == pid || c.finished()));
        self.failure = None;
        self.last_spawn = None;
    }
    fn recruit_now(&mut self) {
        self.last_spawn = Instant::now().checked_sub(self.spawn_delay);
    }
    fn reap(&mut self) -> Option<String> {
        let mut clean_exit = false;
        let mut keep = vec![];
        for mut c in std::mem::take(&mut self.contenders) {
            if c.finished() {
                if self.failure.is_none() {
                    self.failure = c.failure();
                }
                if c.exit.and_then(|s| s.code()) == Some(0) {
                    clean_exit = true;
                }
            } else {
                keep.push(c);
            }
        }
        self.contenders = keep;
        if clean_exit {
            self.spawn_delay = (self.spawn_delay * 2).min(MAX_SPAWN_DELAY);
        }
        if self.contenders.is_empty() {
            self.failure.clone()
        } else {
            None
        }
    }
    fn should_recruit(&mut self, registered: bool) -> bool {
        if self.last_spawn.is_none() && registered {
            self.last_spawn = Some(Instant::now());
        }
        let elapsed = self.last_spawn.map_or(Duration::MAX, |t| t.elapsed());
        self.failure.is_none() && self.contenders.len() < 2 && elapsed >= self.spawn_delay
    }
    fn add(&mut self, c: Contender) {
        self.contenders.push(c);
        self.last_spawn = Some(Instant::now());
    }
}

/// Why `ensure` starts a service (`onStart(reason, previousVersion)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StartReason {
    Missing,
    VersionMismatch,
}

impl StartReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StartReason::Missing => "missing",
            StartReason::VersionMismatch => "version-mismatch",
        }
    }
}

pub type OnStart<'a> = Option<&'a (dyn Fn(StartReason, Option<&str>) + Send + Sync)>;

/// `Service.ensure(options)`
pub async fn ensure(options: &EnsureOptions, on_start: OnStart<'_>) -> anyhow::Result<Endpoint> {
    let started = Instant::now();
    let mut pool = Pool::new();
    let mut timeouts: Option<(Registration, usize)> = None;
    let mut announced = false;
    let mut announce = |reason: StartReason, previous: Option<&str>| {
        if announced {
            return;
        }
        announced = true;
        if let Some(f) = on_start {
            f(reason, previous);
        }
    };
    loop {
        let registration = registered(&options.file, PROBE_TIMEOUT).await;
        if registration.timed_out
            && let Some(info) = &registration.info
        {
            let count = match &timeouts {
                Some((prev, n)) if prev.same_instance(info) => n + 1,
                _ => 1,
            };
            timeouts = Some((info.clone(), count));
            if count >= 3 {
                announce(StartReason::Missing, None);
                tracing::warn!(
                    "Background service is unresponsive; recovery cannot preserve persistent terminals"
                );
                pty_clear(&options.file);
                terminate(info, &options.file).await;
                pool.evict(info.pid);
                pool.recruit_now();
                timeouts = None;
            }
        } else {
            timeouts = None;
        }
        if let Some(service) = registration.service {
            pool.service_answered();
            if !matches_version(service.version.as_deref(), options.version.as_deref()) {
                announce(StartReason::VersionMismatch, service.version.as_deref());
                if service.state != State::Ready {
                    tracing::warn!(
                        "Background service is not ready; replacement cannot preserve persistent terminals"
                    );
                }
                let _ = stop(
                    &options.file,
                    if service.state == State::Ready {
                        Pty::Handoff
                    } else {
                        Pty::Clear
                    },
                )
                .await;
                pool.evict(service.info.pid);
            } else if !service.compatible {
                anyhow::bail!(
                    "Background service uses an incompatible health protocol. Update this client or explicitly restart the service."
                );
            } else if service.state == State::Ready {
                pty_complete(&options.file, &service.info);
                return Ok(service.endpoint);
            } else if service.state == State::Failed {
                anyhow::bail!("Background service failed to start");
            }
        } else {
            if let Some(failed) = pool.reap() {
                anyhow::bail!(failed);
            }
            if pool.should_recruit(registration.info.is_some()) {
                announce(StartReason::Missing, None);
                let mut env: IndexMap<String, Option<String>> = options
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Some(v.clone())))
                    .collect();
                env.insert(
                    "OPENCODE_PTY_HANDOFF".into(),
                    pty_environment(&options.file),
                );
                match Contender::spawn(&options.command, &env) {
                    Ok(c) => pool.add(c),
                    Err(e) => anyhow::bail!(e),
                }
            }
        }
        if started.elapsed() >= ENSURE_LIMIT {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    anyhow::bail!(
        pool.failure
            .unwrap_or_else(|| "Timed out waiting for the background service to start".into())
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pty {
    Handoff,
    Clear,
}

/// `Service.stop({file, pty})`
pub async fn stop(file: &Path, pty: Pty) -> anyhow::Result<()> {
    let info = read_registration(file);
    match (&info, pty) {
        (Some(info), Pty::Handoff) => pty_prepare(file, info).await,
        _ => pty_clear(file),
    }
    if let Some(info) = info {
        terminate(&info, file).await;
    }
    Ok(())
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // A pid that does not fit a positive `pid_t` would make kill(2) address a process group (or every process).
        let Some(pid) = positive_pid(pid) else {
            return false;
        };
        // SAFETY: kill(2) with signal 0 only checks that the process exists; it touches no Rust memory.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn signal(pid: u32, sig: i32) {
    #[cfg(unix)]
    if let Some(pid) = positive_pid(pid) {
        // SAFETY: kill(2) takes plain integers and touches no Rust memory.
        unsafe {
            libc::kill(pid, sig);
        }
    }
    #[cfg(not(unix))]
    let _ = (pid, sig);
}

/// `pid` as a single-process `pid_t`: `None` for 0 and for values above `i32::MAX`, which kill(2) would treat as a
/// process group.
#[cfg(unix)]
fn positive_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|p| *p > 0)
}

async fn wait_stopped(pid: u32) -> bool {
    for _ in 0..=STOP_ATTEMPTS {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(STOP_POLL).await;
    }
    !alive(pid)
}

/// `terminate(info)`: SIGTERM, wait ≤5 s, SIGKILL, then drop the registration if unchanged.
pub async fn terminate(info: &Registration, file: &Path) {
    match read_registration(file) {
        Some(current) if current.same_instance(info) => {}
        _ => return,
    }
    signal(info.pid, 15);
    if !wait_stopped(info.pid).await {
        signal(info.pid, 9);
        if !wait_stopped(info.pid).await {
            tracing::warn!("Server process {} is still running", info.pid);
        }
    }
    if let Some(latest) = read_registration(file)
        && latest.same_instance(info)
    {
        let _ = tokio::fs::remove_file(file).await;
    }
}
