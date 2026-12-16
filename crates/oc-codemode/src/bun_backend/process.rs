//! Worker processes: spawning under the platform sandbox (Seatbelt on macOS, bubblewrap-or-direct
//! on Linux — see `worker_command`), reusing pooled workers within their CPU and memory budget,
//! and per-run CPU limits.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use super::{
    DEFAULT_WORKER_CPU_LIMIT_SECONDS, MAX_POOLED_IDLE_FOOTPRINT_BYTES, MAX_POOLED_RUNS,
    PooledWorker, WorkerChild,
};
use crate::codemode::ResolvedLimits;

pub(super) fn spawn_worker(
    worker: &Path,
    bun: &OsString,
    worker_key: (PathBuf, OsString),
    lifetime_cpu_limit_seconds: u64,
) -> Result<PooledWorker, String> {
    let worker_dir = worker.parent().unwrap_or_else(|| Path::new("."));
    let compiled_worker = worker.extension().is_none();
    let executable = if compiled_worker {
        worker.as_os_str()
    } else {
        bun.as_os_str()
    };
    let mut command = worker_command(worker, executable, compiled_worker)?;
    command
        .current_dir(worker_dir)
        .env_clear()
        .env("TZ", "UTC")
        .env("PATH", "/opt/homebrew/bin:/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_worker_cpu_limit(&mut command, lifetime_cpu_limit_seconds);
    let mut child = WorkerChild(
        command
            .spawn()
            .map_err(|error| format!("Unable to start the Bun Code Mode worker: {error}"))?,
    );
    let Some(stdin) = child.stdin.take() else {
        return Err("Bun Code Mode worker stdin was unavailable.".into());
    };
    let Some(stdout) = child.stdout.take() else {
        return Err("Bun Code Mode worker stdout was unavailable.".into());
    };
    let (tx, rx) = mpsc::sync_channel(8);
    let reader_thread = thread::Builder::new()
        .name("codemode-bun-worker-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.by_ref().take(8 * 1024 * 1024).read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        })
        .map_err(|_| "Unable to start the Bun Code Mode worker reader.".to_string())?;
    Ok(PooledWorker {
        worker_key,
        child,
        stdin: Some(stdin),
        rx,
        reader_thread: Some(reader_thread),
        runs_completed: 0,
        lifetime_cpu_limit_seconds,
    })
}

pub(super) fn take_reusable_worker(
    pool: &Arc<Mutex<Option<PooledWorker>>>,
    worker_key: &(PathBuf, OsString),
    needed_cpu_seconds: u64,
) -> Option<PooledWorker> {
    let mut candidate = pool.lock().ok().and_then(|mut slot| slot.take())?;
    if &candidate.worker_key != worker_key {
        return None;
    }
    if !can_keep_worker(&mut candidate, needed_cpu_seconds) {
        return None;
    }
    if !matches!(candidate.rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return None;
    }
    Some(candidate)
}

pub(super) fn can_keep_worker(worker: &mut PooledWorker, needed_cpu_seconds: u64) -> bool {
    if worker.runs_completed >= MAX_POOLED_RUNS {
        return false;
    }
    if !matches!(worker.child.try_wait(), Ok(None)) {
        return false;
    }
    let Some((phys_footprint, cpu_ns)) = worker_rusage(worker.child.id()) else {
        return false;
    };
    if phys_footprint > MAX_POOLED_IDLE_FOOTPRINT_BYTES {
        return false;
    }
    let lifetime_ns = worker
        .lifetime_cpu_limit_seconds
        .saturating_mul(1_000_000_000);
    let needed_ns = needed_cpu_seconds.saturating_mul(1_000_000_000);
    lifetime_ns.saturating_sub(cpu_ns) > needed_ns
}

/// Builds the platform command that runs the worker binary/script under its OS sandbox.
///
/// macOS: Seatbelt denies writes, network, forks, and execve outside the canonical worker
/// binary; reads remain allowed so dyld and Bun can load.
///
/// Linux: bubblewrap when present (read-only root bind, private network, die-with-parent);
/// otherwise a direct spawn. The direct fallback relies on PsychoScript's API confinement
/// (no Node fs/process/net globals for user code) — the same isolation upstream's in-process
/// Bun worker uses — without the OS-level deny-write/network policy.
#[cfg(target_os = "macos")]
fn worker_command(
    worker: &Path,
    executable: &std::ffi::OsStr,
    compiled_worker: bool,
) -> Result<Command, String> {
    let sandbox = "/usr/bin/sandbox-exec";
    if !Path::new(sandbox).is_file() {
        return Err("macOS sandbox-exec is required for the Bun Code Mode worker.".into());
    }
    let policy = sandbox_policy(Path::new(executable));
    let mut command = Command::new(sandbox);
    command.args(["-p", &policy]).arg("--").arg(executable);
    if !compiled_worker {
        command.arg(worker);
    }
    Ok(command)
}

#[cfg(target_os = "linux")]
fn worker_command(
    worker: &Path,
    executable: &std::ffi::OsStr,
    compiled_worker: bool,
) -> Result<Command, String> {
    let bwrap = "/usr/bin/bwrap";
    let mut command = if Path::new(bwrap).is_file() {
        let mut command = Command::new(bwrap);
        command.args([
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--unshare-net",
            "--die-with-parent",
        ]);
        command.arg(executable);
        command
    } else {
        Command::new(executable)
    };
    if !compiled_worker {
        command.arg(worker);
    }
    Ok(command)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn worker_command(
    _worker: &Path,
    _executable: &std::ffi::OsStr,
    _compiled_worker: bool,
) -> Result<Command, String> {
    Err("The Bun Code Mode worker is unsupported on this platform.".into())
}

/// Builds the macOS Seatbelt profile for the worker. PsychoScript confines user code to the
/// interpreter API (no Node fs/process/net globals); OS policy denies writes, network, forks,
/// and execve outside the canonical worker binary. Reads remain allowed so dyld and Bun can load.
#[cfg(target_os = "macos")]
fn sandbox_policy(executable: &Path) -> String {
    let resolved = std::fs::canonicalize(executable).ok();
    if let Some(path) = resolved
        && let Some(text) = path.to_str()
        && !text.contains('"')
        && !text.contains('\\')
    {
        format!(
            "(version 1) (allow default) (deny file-write*) (deny network*) (deny process-fork) (deny process-exec*) (allow process-exec (literal \"{text}\"))"
        )
    } else {
        "(version 1) (allow default) (deny file-write*) (deny network*) (deny process-fork)".into()
    }
}

// reason: calls an API that its binding crate marks deprecated.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn mach_ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    let &(numer, denom) = TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
        // SAFETY: `info` is a live local `mach_timebase_info` used as the out-parameter.
        unsafe {
            libc::mach_timebase_info(&mut info);
        }
        (u64::from(info.numer.max(1)), u64::from(info.denom.max(1)))
    });
    ((u128::from(ticks) * u128::from(numer)) / u128::from(denom)) as u64
}

#[cfg(target_os = "macos")]
pub(super) fn worker_rusage(pid: u32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: `info` is zeroed storage of the struct `proc_pid_rusage` fills for `RUSAGE_INFO_V2`, and the pointer is valid for the whole call.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: `rc == 0` above means the kernel filled `info`; the all-zero value it started as is also a valid bit pattern for this plain-integer struct.
    let info = unsafe { info.assume_init() };
    let cpu_ticks = info.ri_user_time.saturating_add(info.ri_system_time);
    Some((info.ri_phys_footprint, mach_ticks_to_ns(cpu_ticks)))
}

/// Linux rusage from `/proc/<pid>`: `(VmRSS bytes, CPU nanoseconds)`.
#[cfg(target_os = "linux")]
pub(super) fn worker_rusage(pid: u32) -> Option<(u64, u64)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss_kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse().ok())?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesized comm: state is index 0, utime index 11, stime index 12.
    let after_comm = stat.rsplit(')').next()?;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let ticks: u64 = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    // USER_HZ is invariantly 100 on Linux (the /proc/stat tick unit), independent of CONFIG_HZ.
    let cpu_ns = ticks.saturating_mul(1_000_000_000) / 100;
    Some((rss_kib.saturating_mul(1024), cpu_ns))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn worker_rusage(_pid: u32) -> Option<(u64, u64)> {
    None
}

pub(super) fn worker_cpu_limit_seconds(limits: ResolvedLimits) -> u64 {
    limits
        .timeout_ms
        .map(|ms| ms.div_ceil(1_000).saturating_add(2))
        .unwrap_or(DEFAULT_WORKER_CPU_LIMIT_SECONDS)
}

fn configure_worker_cpu_limit(command: &mut Command, seconds: u64) {
    use std::os::unix::process::CommandExt;
    let soft = libc::rlim_t::try_from(seconds).unwrap_or(libc::rlim_t::MAX);
    let hard = soft.saturating_add(1);
    // SAFETY: The `pre_exec` closure runs between fork and exec and only calls `setrlimit`, which is async-signal-safe and does not allocate.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: soft,
                rlim_max: hard,
            };
            if libc::setrlimit(libc::RLIMIT_CPU, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
}
