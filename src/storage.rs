//! Where omadoc keeps its own files, and how it writes them. omadoc's data
//! lives under the XDG data and state directories, never in Omarchy's
//! configuration, and every write lands atomically so a crash or a full disk
//! leaves the previous version intact rather than a truncated file.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Annotations and anything else worth backing up.
pub fn data_dir() -> PathBuf {
    crate::omarchy::xdg_dir("XDG_DATA_HOME", ".local/share").join("omadoc")
}

/// History that is convenient but disposable, like recent files.
pub fn state_dir() -> PathBuf {
    crate::omarchy::xdg_dir("XDG_STATE_HOME", ".local/state").join("omadoc")
}

pub fn recent_files_path() -> PathBuf {
    state_dir().join("recent.json")
}

/// The page each recently read document was left open at.
pub fn reading_positions_path() -> PathBuf {
    state_dir().join("positions.json")
}

/// Earlier versions kept recent files inside Omarchy's configuration
/// directory. It is still read, so nobody loses their list, but never written.
pub fn legacy_recent_files_path() -> PathBuf {
    crate::omarchy::config_dir().join("omadoc_recent.json")
}

/// The saved recent-files list, from its current place or the legacy one.
pub fn read_recent_files() -> Option<Vec<u8>> {
    fs::read(recent_files_path())
        .or_else(|_| fs::read(legacy_recent_files_path()))
        .ok()
}

/// Writes `bytes` to a temporary file beside `path`, flushes it to disk, and
/// renames it over `path`. A file being replaced keeps its permissions.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if let Ok(meta) = fs::metadata(path) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_writes_replace_content_and_keep_permissions() {
        let dir = std::env::temp_dir().join(format!("omadoc_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("nested/notes.json");

        write_atomic(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");

        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file_alone() {
        let dir = std::env::temp_dir().join(format!("omadoc_atomic_fail_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("keep.json");
        fs::write(&target, b"original").unwrap();
        // A directory where the temp file should go makes creating it fail.
        fs::create_dir_all(dir.join(format!(".keep.json.{}.tmp", std::process::id()))).unwrap();
        assert!(write_atomic(&target, b"replacement").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        let _ = fs::remove_dir_all(&dir);
    }
}
