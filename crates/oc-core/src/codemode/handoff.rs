//! Process-wide planned Code Mode handoff signal (`core/src/codemode/handoff-signal.ts`).

use std::sync::atomic::{AtomicU64, Ordering};

const TTL_MS: u64 = 120_000;
static EXPIRES_AT_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

/// Starts the 120 second planned-handoff window.
pub fn begin() {
    EXPIRES_AT_MS.store(now_ms().saturating_add(TTL_MS), Ordering::Release);
}

/// Clears the signal after an unsuccessful handoff attempt.
pub fn clear() {
    EXPIRES_AT_MS.store(0, Ordering::Release);
}

pub fn active() -> bool {
    now_ms() < EXPIRES_AT_MS.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    #[test]
    fn begin_and_clear_bound_the_handoff_window() {
        super::clear();
        assert!(!super::active());
        super::begin();
        assert!(super::active());
        super::clear();
        assert!(!super::active());
    }
}
