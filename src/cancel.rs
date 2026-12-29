//! Stopping a check of the mod early, because a newer one is waiting.
//!
//! A canceled check skips the files and script that it didn't get to yet, so its results are
//! incomplete and must not be used.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The number of checks that were announced and that were started.
static ANNOUNCED: AtomicU64 = AtomicU64::new(0);
static STARTED: AtomicU64 = AtomicU64::new(0);
/// Is the current check at a part that should be finished first?
static POSTPONED: AtomicBool = AtomicBool::new(false);

/// Cancel the current check, because another one should be done after it. This can be called from
/// any thread. Call [`start_check`] once for each announced check.
pub fn announce_check() {
    ANNOUNCED.fetch_add(1, Ordering::SeqCst);
}

/// Start the next one of the checks that were announced. It's canceled right away if there are more.
pub fn start_check() {
    STARTED.fetch_add(1, Ordering::SeqCst);
}

/// Don't cancel the current check until [`allow_canceling`] is called. This has no effect if it was
/// already canceled.
pub fn postpone_canceling() {
    if !is_canceled() {
        POSTPONED.store(true, Ordering::SeqCst);
    }
}

/// Cancel the current check if another one was announced since [`postpone_canceling`].
pub fn allow_canceling() {
    POSTPONED.store(false, Ordering::SeqCst);
}

/// Always false if checks are not announced.
pub fn is_canceled() -> bool {
    !POSTPONED.load(Ordering::Relaxed)
        && ANNOUNCED.load(Ordering::Relaxed) > STARTED.load(Ordering::Relaxed)
}
