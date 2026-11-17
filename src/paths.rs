use std::env;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

use crate::error::{Error, Result};

pub fn home() -> Result<PathBuf> {
    match env::var_os("HOME") {
        Some(h) if !h.is_empty() => Ok(PathBuf::from(h)),
        _ => Err(Error::new("HOME is not set")),
    }
}

/// `$DEVPROXY_CONFIG`, else `$XDG_CONFIG_HOME/devproxy/config.toml`,
/// else `~/.config/devproxy/config.toml`.
pub fn config_file() -> Result<PathBuf> {
    if let Some(p) = env::var_os("DEVPROXY_CONFIG").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let base = match env::var_os("XDG_CONFIG_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => home()?.join(".config"),
    };
    Ok(base.join("devproxy").join("config.toml"))
}

/// Directory holding the OpenSSH control sockets.
pub fn run_dir() -> Result<PathBuf> {
    Ok(home()?.join(".devproxy").join("run"))
}

/// Creates the run directory (mode 0700) if needed and tightens its mode.
pub fn ensure_run_dir() -> Result<PathBuf> {
    let dir = run_dir()?;
    let fail = |e: std::io::Error| Error::new(format!("cannot create {}: {e}", dir.display()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(fail)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(fail)?;
    Ok(dir)
}
