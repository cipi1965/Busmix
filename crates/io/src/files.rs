//! What the mixer keeps between runs, in a folder of its own.

use crate::Result;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

/// The setup the window saves.
pub const SETUP: &str = "setup.toml";

/// `BUSMIX_HOME`, or the system's usual place.
pub fn folder() -> Result<PathBuf> {
    let from = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let usual = if cfg!(windows) {
        from("APPDATA").map(|p| p.join("Busmix"))
    } else {
        from("HOME").map(|p| p.join("Library/Application Support/Busmix"))
    };
    from("BUSMIX_HOME").or(usual).ok_or("there is no folder for settings".into())
}

/// Replaces a file in one step: if anything goes wrong, the old one stays whole.
pub fn write(path: &Path, text: &str) -> Result<()> {
    let new = path.with_extension("new");
    let write = || {
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        fs::write(&new, text)?;
        File::open(&new)?.sync_all().or_else(|e| if cfg!(windows) { Ok(()) } else { Err(e) })?;
        fs::rename(&new, path)
    };
    write().map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

/// Two mixers would both play to the same virtual microphones. This fails if another one runs; keep the result for as
/// long as the mixer runs.
pub fn only_one() -> Result<File> {
    let path = folder()?.join("lock");
    let open = || {
        fs::create_dir_all(folder()?).map_err(|e| e.to_string())?;
        File::options().create(true).write(true).truncate(false).open(&path).map_err(|e| e.to_string())
    };
    let file = open().map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err("Busmix is already running, in another window or a terminal".into()),
        Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}
