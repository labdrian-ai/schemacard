//! Default locations of the store and the key file.

use std::path::PathBuf;

use anyhow::{Result, anyhow};

/// `~/.local/share/schemacard/schemacard.db` on Linux (the platform data dir).
pub fn default_store_path() -> Result<PathBuf> {
    dirs::data_dir()
        .map(|d| d.join("schemacard").join("schemacard.db"))
        .ok_or_else(|| anyhow!("no data directory; pass --db or set SCHEMACARD_DB"))
}

/// `~/.config/schemacard/key` on Linux (the platform config dir). It is kept
/// apart from the store so that a copy of the store alone reveals no secret.
///
/// On macOS and Windows the platform config and data directories are the
/// same folder, so there the key goes to `~/.config/schemacard/key` to stay
/// out of the store's directory.
pub fn default_key_path() -> Result<PathBuf> {
    let base = if cfg!(any(target_os = "macos", target_os = "windows")) {
        dirs::home_dir().map(|h| h.join(".config"))
    } else {
        dirs::config_dir()
    };
    base.map(|d| d.join("schemacard").join("key"))
        .ok_or_else(|| anyhow!("no config directory; pass --key-file or set SCHEMACARD_KEY_FILE"))
}
