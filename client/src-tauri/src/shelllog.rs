// SPDX-License-Identifier: Apache-2.0 OR MIT
//! §238 shell file log: tray clicks and panel decisions must survive a
//! Finder/autostart launch (stderr goes nowhere there), so a dead-tray
//! report can be traced after the fact.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Rotate once the log passes this size (keeps one `.1` generation).
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
const ROTATE_FAILURE_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);

/// Per-platform log file: macOS `~/Library/Logs/Tetherly/shell.log`,
/// Windows `%LOCALAPPDATA%\Tetherly\logs\shell.log`, else
/// `~/.local/share/tetherly/shell.log`. `None` without a home.
pub fn log_path(os: &str, home: Option<&Path>, local_app_data: Option<&Path>) -> Option<PathBuf> {
    match os {
        "macos" => home.map(|h| h.join("Library/Logs/Tetherly/shell.log")),
        "windows" => local_app_data.map(|d| d.join("Tetherly").join("logs").join("shell.log")),
        _ => home.map(|h| h.join(".local/share/tetherly/shell.log")),
    }
}

/// Whether an existing log of `len` bytes should be rotated.
pub fn needs_rotation(len: u64) -> bool {
    needs_rotation_with_limit(len, MAX_BYTES)
}

fn needs_rotation_with_limit(len: u64, max_bytes: u64) -> bool {
    len > max_bytes
}

/// Append-only log writer that rotates `shell.log` -> `shell.log.1` both on
/// startup and whenever written bytes exceed `max_bytes` at runtime.
pub struct RotatingLogFile {
    path: PathBuf,
    file: Option<std::fs::File>,
    written: u64,
    max_bytes: u64,
    rotate_retry_after: Option<std::time::Instant>,
    rotate_backoff: std::time::Duration,
}

impl RotatingLogFile {
    pub fn open_at_with_limit(path: PathBuf, max_bytes: u64) -> Option<Self> {
        std::fs::create_dir_all(path.parent()?).ok()?;
        if std::fs::metadata(&path)
            .map(|m| needs_rotation_with_limit(m.len(), max_bytes))
            .unwrap_or(false)
        {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Some(Self {
            path,
            file: Some(file),
            written,
            max_bytes,
            rotate_retry_after: None,
            rotate_backoff: ROTATE_FAILURE_BACKOFF,
        })
    }

    fn rotation_allowed(&mut self) -> bool {
        if let Some(until) = self.rotate_retry_after {
            if std::time::Instant::now() < until {
                return false;
            }
            self.rotate_retry_after = None;
        }
        true
    }

    fn reopen_append(&mut self) -> bool {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            self.written = f.metadata().map(|m| m.len()).unwrap_or(self.written);
            self.file = Some(f);
            true
        } else {
            false
        }
    }

    fn rotate(&mut self) {
        self.rotate_with(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)
        });
    }

    fn rotate_with<F>(&mut self, open_fresh: F)
    where
        F: FnOnce(&Path) -> std::io::Result<std::fs::File>,
    {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let backup = self.path.with_extension("log.1");
        let renamed = if std::fs::rename(&self.path, &backup).is_ok() {
            true
        } else {
            let _ = std::fs::remove_file(&backup);
            std::fs::rename(&self.path, &backup).is_ok()
        };
        if renamed {
            self.written = 0;
            if let Ok(f) = open_fresh(&self.path) {
                self.file = Some(f);
                self.rotate_retry_after = None;
            } else {
                self.rotate_retry_after = Some(std::time::Instant::now() + self.rotate_backoff);
            }
        } else {
            // Preserve the active log instead of truncating it when backup rename fails.
            let _ = self.reopen_append();
            self.rotate_retry_after = Some(std::time::Instant::now() + self.rotate_backoff);
        }
    }
}

impl Write for RotatingLogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.file.is_some()
            && self.written > 0
            && self.rotation_allowed()
            && needs_rotation_with_limit(
                self.written.saturating_add(buf.len() as u64),
                self.max_bytes,
            )
        {
            self.rotate();
        }
        if self.file.is_none() {
            let _ = self.reopen_append();
        }
        let Some(f) = self.file.as_mut() else {
            return Err(std::io::Error::other("shell log handle unavailable"));
        };
        let n = f.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        if self.rotation_allowed() && needs_rotation_with_limit(self.written, self.max_bytes) {
            self.rotate();
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
    }
}

/// Resolve the default platform `shell.log` path from environment variables.
pub fn default_log_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let lad = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    log_path(std::env::consts::OS, home.as_deref(), lad.as_deref())
}

/// Open the shell log for append (creating parents, rotating when large).
pub fn open() -> Option<(PathBuf, RotatingLogFile)> {
    let path = default_log_path()?;
    let writer = RotatingLogFile::open_at_with_limit(path.clone(), MAX_BYTES)?;
    Some((path, writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_log_lives_in_library_logs() {
        assert_eq!(
            log_path("macos", Some(Path::new("/Users/u")), None),
            Some(PathBuf::from("/Users/u/Library/Logs/Tetherly/shell.log"))
        );
    }

    #[test]
    fn windows_log_lives_in_local_app_data() {
        assert_eq!(
            log_path("windows", None, Some(Path::new("C:/L"))),
            Some(
                PathBuf::from("C:/L")
                    .join("Tetherly")
                    .join("logs")
                    .join("shell.log")
            )
        );
        assert_eq!(log_path("windows", Some(Path::new("/h")), None), None);
    }

    #[test]
    fn rotation_threshold() {
        assert_eq!(MAX_BYTES, 5 * 1024 * 1024);
        assert!(!needs_rotation(MAX_BYTES));
        assert!(needs_rotation(MAX_BYTES + 1));
    }

    #[test]
    fn runtime_rotation_moves_active_log_to_dot_1_when_limit_exceeded() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-shelllog-rot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("shell.log");
        let mut writer = RotatingLogFile::open_at_with_limit(path.clone(), 32).unwrap();
        writer.write_all(b"01234567890123456789").unwrap(); // 20 bytes
        writer.flush().unwrap();
        assert!(!path.with_extension("log.1").exists());

        // Writing 20 more bytes exceeds 32 bytes -> rotates previous 20 bytes to shell.log.1
        writer.write_all(b"abcdefghijklmnopqrst").unwrap();
        writer.flush().unwrap();
        assert_eq!(
            std::fs::read(path.with_extension("log.1")).unwrap(),
            b"01234567890123456789"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdefghijklmnopqrst");

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_failure_preserves_active_log_and_respects_backoff() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-shelllog-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("shell.log");
        let backup = path.with_extension("log.1");
        let mut writer = RotatingLogFile::open_at_with_limit(path.clone(), 32).unwrap();
        writer.rotate_backoff = std::time::Duration::from_millis(40);
        writer.write_all(b"01234567890123456789").unwrap(); // 20 bytes
        writer.flush().unwrap();

        // Non-empty directory at `.1` causes rename & remove_file to fail on all platforms.
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("lock"), b"busy").unwrap();

        // Exceeding limit must NOT truncate the active log when rename fails.
        writer.write_all(b"abcdefghijklmnopqrst").unwrap();
        writer.flush().unwrap();
        assert!(writer.rotate_retry_after.is_some());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"01234567890123456789abcdefghijklmnopqrst"
        );

        // Removing blocker inside backoff window does not immediately rotate yet.
        std::fs::remove_dir_all(&backup).unwrap();
        writer.write_all(b"12345").unwrap();
        writer.flush().unwrap();
        assert!(!backup.exists());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"01234567890123456789abcdefghijklmnopqrst12345"
        );

        // Once backoff expires, rotation succeeds normally.
        std::thread::sleep(std::time::Duration::from_millis(55));
        writer.write_all(b"Z").unwrap();
        writer.flush().unwrap();
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"01234567890123456789abcdefghijklmnopqrst12345"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"Z");

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_lazily_reopens_unavailable_log_handle() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-shelllog-reopen-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("logs");
        // Regular file at parent directory blocks creating `logs/shell.log`.
        std::fs::write(&blocker, b"not-a-dir").unwrap();
        let path = blocker.join("shell.log");
        let mut writer = RotatingLogFile {
            path: path.clone(),
            file: None,
            written: 0,
            max_bytes: 1024,
            rotate_retry_after: None,
            rotate_backoff: ROTATE_FAILURE_BACKOFF,
        };

        let err = writer.write_all(b"blocked").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert!(writer.file.is_none());

        // Clear blocker: subsequent write lazily reopens in append mode and recovers.
        std::fs::remove_file(&blocker).unwrap();
        writer.write_all(b"recovered-line\n").unwrap();
        writer.flush().unwrap();
        assert!(writer.file.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), b"recovered-line\n");

        // Drop handle manually and verify lazy reopen appends rather than truncating.
        writer.file = None;
        writer.write_all(b"second-line\n").unwrap();
        writer.flush().unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"recovered-line\nsecond-line\n"
        );

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_rename_open_failure_preserves_backup_and_sets_backoff() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-shelllog-open-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("shell.log");
        let backup = path.with_extension("log.1");
        let mut writer = RotatingLogFile::open_at_with_limit(path.clone(), 32).unwrap();
        writer.rotate_backoff = std::time::Duration::from_secs(30);
        writer.write_all(b"01234567890123456789").unwrap();
        writer.flush().unwrap();

        writer.rotate_with(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected open error",
            ))
        });
        assert!(writer.file.is_none());
        assert_eq!(writer.written, 0);
        assert!(writer.rotate_retry_after.is_some());
        assert_eq!(std::fs::read(&backup).unwrap(), b"01234567890123456789");

        // Even if backoff has elapsed and opening `shell.log` keeps failing,
        // subsequent writes must NOT re-enter rotate() and delete `shell.log.1`.
        writer.rotate_retry_after = None;
        std::fs::create_dir_all(&path).unwrap();
        let err = writer.write_all(b"abcdefghijklmnopqrst").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert!(writer.file.is_none());
        assert_eq!(std::fs::read(&backup).unwrap(), b"01234567890123456789");

        // Clearing the blocker lets write() reopen cleanly without touching `shell.log.1`.
        std::fs::remove_dir_all(&path).unwrap();
        writer.write_all(b"abcdefghijklmnopqrst").unwrap();
        writer.flush().unwrap();
        assert!(writer.file.is_some());
        assert_eq!(std::fs::read(&backup).unwrap(), b"01234567890123456789");
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdefghijklmnopqrst");

        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
