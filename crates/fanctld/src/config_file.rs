//! The config file, `%APPDATA%\mdfan\config.toml`, checked once per tick by its modification
//! time (one metadata call, no watcher thread). The window writes it atomically (temp file,
//! then rename), so a changed time always means a whole new file.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use fanctl_core::board::BoardDescription;
use fanctl_core::config::{Config, config_path};

use crate::daemon::ConfigLoad;

/// Seconds between 1601-01-01 (Windows file times) and 1970-01-01, in 100 ns units.
const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;

/// A modification time in Windows file-time units (100 ns since 1601), as the status block
/// carries it; 0 means "no file".
pub fn filetime(time: SystemTime) -> u64 {
    let since_unix = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    UNIX_EPOCH_AS_FILETIME + (since_unix.as_nanos() / 100) as u64
}

/// After this many polls in a row that hit an I/O error (not "no file"), the error is reported
/// once as a refused config, so a file that stays unreadable does not go unnoticed.
const REPORT_IO_ERROR_AFTER: u32 = 10;

pub struct ConfigFile {
    path: Option<PathBuf>,
    board: &'static BoardDescription,
    /// The modification time last read (accepted or not); 0 when the file was missing.
    seen: u64,
    /// Polls in a row that hit an I/O error; the file is retried each time.
    io_failures: u32,
}

impl ConfigFile {
    pub fn new(board: &'static BoardDescription) -> Self {
        ConfigFile { path: config_path(), board, seen: u64::MAX, io_failures: 0 }
    }

    /// The file's modification time; `Ok(0)` only when there is no file.
    fn mtime(&self) -> std::io::Result<u64> {
        let Some(path) = &self.path else { return Ok(0) };
        match std::fs::metadata(path).and_then(|meta| meta.modified()) {
            Ok(time) => Ok(filetime(time)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error),
        }
    }

    /// An I/O error other than "no file": nothing changes and the next poll tries again (a
    /// scanner or sync tool holding the file for a moment), until it has lasted long enough to
    /// report.
    fn io_error(&mut self, error: &std::io::Error) -> Option<ConfigLoad> {
        self.io_failures = self.io_failures.saturating_add(1);
        (self.io_failures == REPORT_IO_ERROR_AFTER).then(|| {
            let path = self.path.as_ref().map_or_else(String::new, |path| path.display().to_string());
            Err(format!("{path} could not be read: {error}"))
        })
    }

    /// The config to start with: the file, or the built-in default for the board when
    /// there is none. A file that is refused also starts the default, with the error to show.
    pub fn initial(&mut self) -> (Config, u64, Option<String>) {
        match self.poll() {
            Some(Ok((config, mtime))) => (config, mtime, None),
            Some(Err(error)) => (Config::generic_for(self.board), 0, Some(error)),
            None => (Config::generic_for(self.board), 0, None),
        }
    }

    /// `Some` when the file changed since the last call: the new config, or why it is refused.
    /// A file that disappears means the built-in default again.
    pub fn poll(&mut self) -> Option<ConfigLoad> {
        let mtime = match self.mtime() {
            Ok(mtime) => mtime,
            Err(error) => return self.io_error(&error),
        };
        if mtime == self.seen {
            self.io_failures = 0;
            return None;
        }
        let text = match self.path.as_ref().map(std::fs::read_to_string) {
            Some(Ok(text)) if mtime != 0 => Some(text),
            None | Some(Ok(_)) => None,
            // Gone between the two calls: the same as no file.
            Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
            Some(Err(error)) => return self.io_error(&error),
        };
        self.io_failures = 0;
        let Some(text) = text else {
            self.seen = 0;
            return Some(Ok((Config::generic_for(self.board), 0)));
        };
        self.seen = mtime;
        let parsed = Config::from_toml_for_board(&text, Some(self.board)).map(|config| (config, mtime));
        Some(parsed.map_err(|error| format!("config.toml: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn file_time_units() {
        assert_eq!(filetime(UNIX_EPOCH), UNIX_EPOCH_AS_FILETIME);
        assert_eq!(filetime(UNIX_EPOCH + Duration::from_secs(1)), UNIX_EPOCH_AS_FILETIME + 10_000_000);
    }

    #[test]
    fn reads_changes_once_and_refuses_bad_files() {
        let dir = std::env::temp_dir().join(format!("mdfan-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let mut file = ConfigFile { path: Some(path.clone()), board: fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI, seen: u64::MAX, io_failures: 0 };

        // No file: the default, once.
        assert!(matches!(file.poll(), Some(Ok((_, 0)))));
        assert!(file.poll().is_none());

        std::fs::write(&path, Config::example().to_toml()).unwrap();
        assert!(matches!(file.poll(), Some(Ok((_, mtime))) if mtime > 0));
        assert!(file.poll().is_none());

        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, "poll_interval_ms = \"fast\"").unwrap();
        // Some filesystems keep coarse times; force the change to be seen.
        file.seen = 1;
        assert!(matches!(file.poll(), Some(Err(error)) if error.contains("config.toml")));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_file_is_retried_not_refused_and_reported_once_if_it_stays() {
        let dir = std::env::temp_dir().join(format!("mdfan-config-io-test-{}", std::process::id()));
        // A folder where the file should be: its metadata reads, the read itself fails with an
        // error that is not "not found".
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&path).unwrap();
        let mut file = ConfigFile { path: Some(path.clone()), board: fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI, seen: u64::MAX, io_failures: 0 };
        for _ in 1..REPORT_IO_ERROR_AFTER {
            assert!(file.poll().is_none(), "a passing read error changes nothing");
        }
        assert!(matches!(file.poll(), Some(Err(error)) if error.contains("could not be read")));
        assert!(file.poll().is_none(), "reported once");
        assert_eq!(file.seen, u64::MAX, "never taken as read, so it is retried");

        // It becomes readable: applied at once.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, Config::example().to_toml()).unwrap();
        assert!(matches!(file.poll(), Some(Ok((_, mtime))) if mtime > 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
