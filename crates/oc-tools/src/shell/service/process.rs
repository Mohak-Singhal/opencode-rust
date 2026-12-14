//! Killing a spawned command's whole process tree: its process group on Unix, its job object on
//! Windows.

#[cfg(unix)]
use std::time::Duration;

use super::Active;

#[cfg(unix)]
fn kill_group(pid: u32, signal: i32) {
    // SAFETY: plain libc call with a process-group id we spawned.
    unsafe {
        libc::kill(-(pid as i32), signal);
    }
}

/// Stops the command and what it started: SIGTERM to its process group, then SIGKILL after 3 s. Windows has no
/// signal to ask with, so the whole tree ends at once, as `taskkill /T /F` ends it upstream: through the command's
/// Job Object, which needs no helper process and also holds what the command was starting meanwhile, or with
/// `taskkill` when the command has none.
pub(super) fn kill_tree(active: &Active) {
    #[cfg(windows)]
    if active.job.as_ref().is_some_and(|job| job.terminate()) {
        return;
    }
    let Some(pid) = active.pid else { return };
    #[cfg(unix)]
    {
        kill_group(pid, libc::SIGTERM);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            kill_group(pid, libc::SIGKILL);
        });
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/pid", &pid.to_string(), "/T", "/F"])
            .output();
    }
}

#[cfg(windows)]
pub(super) mod windows_job {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    /// A Job Object holding one command's processes; processes they start join it too.
    pub struct Job(HANDLE);

    // SAFETY: a Job Object handle can be used and closed from any thread.
    unsafe impl Send for Job {}
    // SAFETY: same as `Send`: the handle is only passed to thread-safe Win32 calls.
    unsafe impl Sync for Job {}

    impl Job {
        /// A new Job Object holding `process` (a handle with PROCESS_SET_QUOTA and PROCESS_TERMINATE access, as
        /// the spawner's handle has).
        pub fn assign(process: HANDLE) -> Option<Job> {
            // SAFETY: plain Win32 calls; the job handle is owned by the returned `Job` (or closed here).
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                if AssignProcessToJobObject(job, process) == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(Job(job))
            }
        }

        /// Ends every process in the job, with exit code 1 as `taskkill /F` gives them.
        pub fn terminate(&self) -> bool {
            // SAFETY: the handle is valid until drop.
            unsafe { TerminateJobObject(self.0, 1) != 0 }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: owned handle, closed once. Closing it leaves the processes running.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
