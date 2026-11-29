//! The `vic3-tiger` and `vic3-tiger-auto` applications, built on top of `tiger-lib`.

mod auto;
mod gamedir;
mod tiger;
mod version;

pub use auto::run as auto;
pub use tiger::run as tiger;

/// Tiger does a lot of allocation from many threads at once. jemalloc handles that with far
/// fewer page faults than the system allocator. It doesn't support Windows.
#[cfg(not(windows))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// Full name of the game.
const GAME_NAME: &str = "Victoria 3";
/// Shortened name of the game.
const GAME_NAME_SHORT: &str = "Vic3";
/// Latest supported game version.
const GAME_VERSION: &str = "1.15.2 (Ivan-Chai)";
/// Steam app ID of the game.
const APP_ID: u32 = 529_340;
/// A file that should be present if this is the correct game directory.
const SIGNATURE_FILE: &str = "game/events/titanic_events.txt";
/// The directory under the Paradox Interactive directory for local files.
const PARADOX_DIR: &str = "Victoria 3";
