//! Helpers for files DevProxy edits but does not own (browser user.js,
//! ~/.ssh/config): a marked block that can be replaced or removed, and
//! writes that never leave a half-written file.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Removes the lines from `begin` to `end` (inclusive), then appends
/// `block` if given. Everything else is kept as it was.
pub fn with_block(existing: &str, begin: &str, end: &str, block: Option<&str>) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in existing.lines() {
        if line == begin {
            inside = true;
        } else if inside && line == end {
            inside = false;
        } else if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    if let Some(b) = block {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(b);
    }
    out
}

pub fn read_or_empty(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(Error::new(format!("cannot read {}: {e}", path.display()))),
    }
}

/// Writes through a temp file and rename. Follows a symlink to its target
/// (dotfile managers) and keeps the existing mode; new files get `new_mode`.
pub fn write_atomic(path: &Path, text: &str, new_mode: u32) -> Result<()> {
    let target: PathBuf = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mode = fs::metadata(&target)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(new_mode);
    let mut tmp_name = target.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".devproxy-tmp");
    let tmp = target.with_file_name(tmp_name);

    let fail = |e: io::Error| Error::new(format!("cannot write {}: {e}", target.display()));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(fail)?;
    f.write_all(text.as_bytes()).map_err(fail)?;
    f.sync_all().map_err(fail)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).map_err(fail)?;
    fs::rename(&tmp, &target).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: &str = "# BEGIN x";
    const E: &str = "# END x";

    #[test]
    fn block_is_replaced_not_duplicated() {
        let user = "Host a\n  User me\n";
        let once = with_block(user, B, E, Some("# BEGIN x\none\n# END x\n"));
        let twice = with_block(&once, B, E, Some("# BEGIN x\ntwo\n# END x\n"));
        assert_eq!(twice, "Host a\n  User me\n\n# BEGIN x\ntwo\n# END x\n");
        assert_eq!(with_block(&twice, B, E, None), user);
        assert_eq!(
            with_block("", B, E, Some("# BEGIN x\n# END x\n")),
            "# BEGIN x\n# END x\n"
        );
    }

    #[test]
    fn write_atomic_keeps_mode_and_follows_symlink() {
        let dir = std::env::temp_dir().join(format!("devproxy-managed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write_atomic(&link, "new", 0o644).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let fresh = dir.join("fresh");
        write_atomic(&fresh, "x", 0o600).unwrap();
        assert_eq!(
            fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
