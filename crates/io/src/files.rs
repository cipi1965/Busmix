//! What the mixer keeps between runs, in a folder of its own.

use crate::Result;
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The setup the window saves.
pub const SETUP: &str = "setup.toml";

fn from(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn usual() -> Result<PathBuf> {
    let usual = if cfg!(windows) {
        from("APPDATA").map(|p| p.join("Busmix"))
    } else {
        from("HOME").map(|p| p.join("Library/Application Support/Busmix"))
    };
    usual.ok_or("there is no folder for settings".into())
}

/// `BUSMIX_HOME`, or the system's usual place.
pub fn folder() -> Result<PathBuf> {
    from("BUSMIX_HOME").map_or_else(usual, Ok)
}

/// Replaces a file in one step: if anything goes wrong, the old one stays whole.
pub fn write(path: &Path, text: &str) -> Result<()> {
    replace(path, text, false)
}
/// The same for something other users of the computer mustn't read
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    replace(path, text, true)
}

fn replace(path: &Path, text: &str, private: bool) -> Result<()> {
    let new = path.with_extension("new");
    let write = || {
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let mut options = File::options();
        options.write(true).create(true).truncate(true);
        // on Windows, the folder already is only for its user
        #[cfg(unix)]
        if private {
            // one left from before keeps the rights it has
            let _ = fs::remove_file(&new);
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        #[cfg(windows)]
        let _ = private;
        options.open(&new)?.write_all(text.as_bytes())?;
        File::open(&new)?.sync_all().or_else(|e| if cfg!(windows) { Ok(()) } else { Err(e) })?;
        fs::rename(&new, path)
    };
    write().map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

/// The right to create, rename and remove the virtual devices, which all programs of a user share.
pub struct Only(#[allow(dead_code)] File);

/// Two mixers would take the virtual devices from each other. This fails if another one runs.
pub fn only_one() -> Result<Only> {
    // the same place for all, whatever `BUSMIX_HOME` is
    let folder = usual()?;
    let path = folder.join("lock");
    let open = || {
        fs::create_dir_all(&folder)?;
        File::options().create(true).write(true).truncate(false).open(&path)
    };
    let file = open().map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Only(file)),
        Err(TryLockError::WouldBlock) => Err("Busmix is already running, in another window or a terminal".into()),
        Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}
