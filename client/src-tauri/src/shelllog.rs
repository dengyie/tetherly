// SPDX-License-Identifier: Apache-2.0 OR MIT
//! §238 shell file log: tray clicks and panel decisions must survive a
//! Finder/autostart launch (stderr goes nowhere there), so a dead-tray
//! report can be traced after the fact.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Rotate once the log passes this size (keeps one `.1` generation).
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;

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
        })
    }

    fn rotate(&mut self) {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let backup = self.path.with_extension("log.1");
        if std::fs::rename(&self.path, &backup).is_err() {
            let _ = std::fs::remove_file(&backup);
            let _ = std::fs::rename(&self.path, &backup);
        }
        if let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)
        {
            self.file = Some(f);
            self.written = 0;
        }
    }
}

impl Write for RotatingLogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written > 0
            && needs_rotation_with_limit(
                self.written.saturating_add(buf.len() as u64),
                self.max_bytes,
            )
        {
            self.rotate();
        }
        let Some(f) = self.file.as_mut() else {
            return Err(std::io::Error::other("shell log handle unavailable"));
        };
        let n = f.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        if needs_rotation_with_limit(self.written, self.max_bytes) {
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
}
