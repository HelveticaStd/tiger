//! Stopping a check of the mod early, because a newer one is waiting.
//!
//! A canceled check skips the files and script that it didn't get to yet, so its results are
//! incomplete and must not be used.

use std::sync::atomic::{AtomicU64, Ordering};

/// The number of checks that were announced and that were started.
static ANNOUNCED: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicU64 = AtomicU64::new(0);

/// Cancel the current check, because another one should be done after it. This can be called from
/// any thread. Call [`start_check`] once for each announced check.
pub fn announce_check() {
    ANNOUNCED.fetch_add(1, Ordering::SeqCst);
}

/// Start the next one of the checks that were announced. It's canceled right away if there are more.
pub fn start_check() {
    STARTED.fetch_add(1, Ordering::SeqCst);
}

/// Always false if checks are not announced.
pub fn is_canceled() -> bool {
    ANNOUNCED.load(Ordering::Relaxed) > STARTED.load(Ordering::Relaxed)
}
