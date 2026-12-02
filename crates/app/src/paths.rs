//! The paths a front-end hands to the session.
//!
//! Desktop front-ends leave this unset and the platform defaults apply. The Flutter bridge installs
//! it once from the host (Dart/Kotlin on Android), so `app` and `library` do not need platform
//! branches for the config, cache, media root or log directory.
//!
//! The cache directory itself lives in `library::cache_root` — `library` is below `app` in the
//! dependency graph and the TUI opens the database through `LibraryDb::open_default()` without ever
//! talking to `app`. Installing a session cache root therefore also installs it there, which keeps
//! the TUI, the Flutter desktop build and Android on one layout: `<cache>/library.sqlite3`.

use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPaths {
    /// The config file the session runs on (and may write).
    pub config: Option<PathBuf>,
    /// The cache/database directory; Android uses the app's files directory, not its cache.
    pub cache: Option<PathBuf>,
    /// What `~` expands to when a config lists folders.
    pub media_home: Option<PathBuf>,
    /// The directory the bridge writes `bridge.log` into.
    pub log_dir: Option<PathBuf>,
}

static PATHS: OnceLock<SessionPaths> = OnceLock::new();

/// Installs the session paths. A hot restart may call this again with the same values; the first
/// installation wins so one session cannot quietly switch databases.
pub fn install(paths: SessionPaths) {
    if let Some(cache) = paths.cache.clone() {
        library::install_cache_root(cache);
    }
    let _ = PATHS.set(paths);
}

pub fn current() -> Option<&'static SessionPaths> {
    PATHS.get()
}

pub fn config() -> Option<PathBuf> {
    current().and_then(|paths| paths.config.clone())
}

/// The cache directory as a front-end supplied it, if any.
pub fn cache() -> Option<PathBuf> {
    current().and_then(|paths| paths.cache.clone())
}

/// The cache directory the session actually writes into: the front-end's, `$PIPEFADER_CACHE`, or the
/// platform default.
pub fn cache_dir() -> PathBuf {
    library::cache_root()
}

/// The library database. One file name for every front-end and platform.
pub fn library_db() -> PathBuf {
    cache_dir().join("library.sqlite3")
}

pub fn media_home() -> Option<PathBuf> {
    current().and_then(|paths| paths.media_home.clone())
}

pub fn log_dir() -> Option<PathBuf> {
    current()
        .and_then(|paths| paths.log_dir.clone())
        .or_else(|| Some(cache_dir().join("logs")))
}
