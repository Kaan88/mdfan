//! Reload the selected TOML when it is edited, replaced or selected.

use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_core::config::Config;
use fanctl_core::configurations::{Configurations, Name, read_config, read_selector};
use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_SHARE_READ, FILE_SHARE_DELETE, FileBasicInfo, GetFileInformationByHandleEx, GetFileInformationByHandle};

use crate::daemon::ConfigLoad;

const REPORT_IO_ERROR_AFTER: u32 = 10;
/// A selector or file refused with unchanged metadata is read again after this long: a failed
/// read may be transient, and an in-place repair can keep every stamp.
const REVALIDATE_FAILED: Duration = Duration::from_secs(5);
/// An accepted file with unchanged metadata is compared again after this long, for stores whose
/// stamps cannot tell revisions apart. An identical configuration is not applied again.
const REVALIDATE_ACCEPTED: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    // Use the file ID as well as the timestamp: a temp file renamed over the previous
    // version can have the same timestamp on Windows.
    volume: u32,
    file_id: u64,
    modified: u64,
    changed: i64,
    len: u64,
}

fn open_with_stamp(path: &std::path::Path) -> io::Result<(File, FileStamp)> {
    let file = File::options().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path)?;
    let mut basic = FILE_BASIC_INFO::default();
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, (&raw mut basic).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is owned by `file` and the output structure is valid and writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let join = |high, low| (u64::from(high) << 32) | u64::from(low);
    let stamp = FileStamp {
        volume: info.dwVolumeSerialNumber,
        changed: basic.ChangeTime,
        file_id: join(info.nFileIndexHigh, info.nFileIndexLow),
        modified: join(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime),
        len: join(info.nFileSizeHigh, info.nFileSizeLow),
    };
    Ok((file, stamp))
}

fn still_current(path: &std::path::Path, expected: FileStamp) -> bool {
    open_with_stamp(path).is_ok_and(|(_, stamp)| stamp == expected)
}

pub struct ConfigFile {
    store: Result<Configurations, String>,
    board: Option<&'static BoardDescription>,
    initialized: bool,
    selector: Option<(FileStamp, Result<Name, String>, Instant)>,
    /// The last file read: name, stamp, when, and whether it was accepted.
    seen: Option<(Name, FileStamp, Instant, bool)>,
    accepted: Option<Name>,
    accepted_revision: Option<u32>,
    io_failures: u32,
    reported: Option<String>,
    #[cfg(test)]
    content_reads: u32,
}

impl ConfigFile {
    pub fn new(board: Option<&'static BoardDescription>) -> Self {
        Self::with_store(board, Configurations::for_user().map_err(|e| e.to_string()))
    }

    fn with_store(board: Option<&'static BoardDescription>, store: Result<Configurations, String>) -> Self {
        Self {
            store,
            board,
            initialized: false,
            selector: None,
            seen: None,
            accepted: None,
            accepted_revision: None,
            io_failures: 0,
            reported: None,
            #[cfg(test)]
            content_reads: 0,
        }
    }

    fn defaults(&self) -> Config {
        self.board.map_or_else(
            || Config {
                channels: Vec::new(),
                ..Config::generic()
            },
            Config::generic_for,
        )
    }

    pub fn menu_entries(&self) -> io::Result<(Vec<Name>, Option<Name>)> {
        let store = self.store.as_ref().map_err(|e| io::Error::other(e.clone()))?;
        Ok((store.list()?, self.accepted.clone()))
    }

    pub fn switch(&self, name: &Name) -> io::Result<()> {
        self.store
            .as_ref()
            .map_err(|e| io::Error::other(e.clone()))?
            .select(name, self.board)
            .map(|_| ())
    }

    fn failed(&mut self, error: String, immediately: bool) -> Option<ConfigLoad> {
        self.io_failures = self.io_failures.saturating_add(1);
        if (self.accepted.is_none() || immediately || self.io_failures >= REPORT_IO_ERROR_AFTER) && self.reported.as_ref() != Some(&error) {
            self.reported = Some(error.clone());
            return Some(Err(error));
        }
        None
    }

    #[cfg(test)]
    pub fn initial(&mut self) -> (Config, u64, Option<String>) {
        match self.poll() {
            Some(Ok((config, mtime, _))) => (config, mtime, None),
            other => {
                let mut bios = self.defaults();
                bios.channels.clear();
                let error = other.and_then(Result::err).unwrap_or_else(|| "No configuration was accepted".into());
                (bios, 0, Some(error))
            }
        }
    }

    pub fn poll(&mut self) -> Option<ConfigLoad> {
        self.poll_at(Instant::now())
    }

    fn poll_at(&mut self, now: Instant) -> Option<ConfigLoad> {
        let store = match &self.store {
            Ok(store) => store,
            Err(error) => return self.failed(error.clone(), true),
        };
        if !self.initialized {
            if let Err(error) = store.initialize(&self.defaults()) {
                return self.failed(format!("Could not initialize configurations: {error}"), false);
            }
            self.initialized = true;
        }
        let (selector, selector_stamp) = match open_with_stamp(&store.selector()) {
            Ok(opened) => opened,
            Err(error) => {
                self.seen = None;
                self.selector = None;
                return self.failed(format!("active.txt: {error}"), true);
            }
        };
        if self.selector.as_ref().is_none_or(|(stamp, name, at)| {
            *stamp != selector_stamp || (name.is_err() && now.duration_since(*at) >= REVALIDATE_FAILED)
        }) {
            #[cfg(test)]
            { self.content_reads += 1; }
            self.selector = Some((selector_stamp, read_selector(selector).map_err(|e| e.to_string()), now));
        }
        let name = match &self.selector.as_ref().unwrap().1 {
            Ok(name) => name,
            Err(error) => {
                self.seen = None;
                return self.failed(format!("active.txt: {error}"), true);
            }
        };
        let (file, stamp) = match open_with_stamp(&store.path(name)) {
            Ok(opened) => opened,
            Err(error) => {
                self.seen = None;
                return self.failed(format!("{name}.toml: {error}"), error.kind() == io::ErrorKind::NotFound);
            }
        };
        // Preserve the display spelling on case-only renames too.
        let same = self.seen.as_ref().filter(|(last, previous, _, _)| last.as_str() == name.as_str() && *previous == stamp);
        if same.is_some_and(|&(_, _, at, accepted)| {
            now.duration_since(at) < if accepted { REVALIDATE_ACCEPTED } else { REVALIDATE_FAILED }
        }) {
            self.io_failures = 0;
            return None;
        }
        let revalidating = same.is_some_and(|&(_, _, _, accepted)| accepted);
        #[cfg(test)]
        { self.content_reads += 1; }
        let candidate = read_config(file, self.board);
        // Recheck both names after parsing. Atomic replacements leave the earlier handles valid.
        if !still_current(&store.selector(), selector_stamp) || !still_current(&store.path(name), stamp) {
            self.seen = None;
            return None; // retry the latest pair on the next poll
        }
        match candidate {
            Ok(config) if revalidating && self.accepted_revision == Some(config.revision()) => {
                // The same bytes in effect: nothing to apply.
                self.seen = Some((name.clone(), stamp, now, true));
                self.io_failures = 0;
                None
            }
            Ok(config) => {
                self.seen = Some((name.clone(), stamp, now, true));
                self.accepted = Some(name.clone());
                self.accepted_revision = Some(config.revision());
                self.io_failures = 0;
                self.reported = None;
                Some(Ok((config, stamp.modified, name.clone())))
            }
            Err(error) => {
                let invalid = error.kind() == io::ErrorKind::InvalidData;
                if invalid {
                    self.seen = Some((name.clone(), stamp, now, false));
                }
                self.failed(
                    format!("{name}.toml: {error}"),
                    invalid || error.kind() == io::ErrorKind::NotFound,
                )
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use std::path::Path;
    use std::time::SystemTime;

    struct TempStore(std::path::PathBuf);

    impl TempStore {
        fn new(label: &str) -> Self {
            let root =
                Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(".config-test-{label}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn set_modified(path: &Path, time: SystemTime) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
    }

    #[test]
    #[ignore = "times two real config polls per one-second control tick"]
    fn perf_config_poll() {
        with_perf_config("perf-poll", |file| {
            let n = crate::perf::measure("two unchanged config polls", 10000, || {
                assert!(file.poll().is_none());
                assert!(file.poll().is_none());
            });
            assert_eq!(file.content_reads, 0);
            n
        });
    }

    pub(crate) fn with_perf_config(label: &str, run: impl FnOnce(&mut ConfigFile) -> u32) {
        let temp = TempStore::new(label);
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(Configurations::new(temp.0.clone())));
        assert!(file.initial().2.is_none());
        file.content_reads = 0;
        let n = run(&mut file);
        println!("file content reads/tick: {}", f64::from(file.content_reads) / f64::from(n));
    }

    #[test]
    fn watches_the_selected_name_and_refuses_a_broken_switch() {
        let temp = TempStore::new("switch");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        let (config, mtime, error) = file.initial();
        assert_eq!(config, Config::generic_for(BOARD));
        assert!(mtime > 0 && error.is_none());
        assert!(file.poll().is_none());

        let night = Name::parse("Night").unwrap();
        store.create(&night, &Config::example()).unwrap();
        // Even if both files have identical modification times, the selector is a new key.
        let modified = std::fs::metadata(store.path(&Name::default())).unwrap().modified().unwrap();
        set_modified(&store.path(&night), modified);
        std::fs::write(temp.0.join("active.txt"), "Night\n").unwrap();
        assert!(matches!(file.poll(), Some(Ok((config, stamp, _))) if config == Config::example() && stamp == mtime));
        assert_eq!(file.accepted.as_ref(), Some(&night));
        let broken = Name::parse("Broken").unwrap();
        let path = store.path(&broken);
        let valid = Config::generic().to_toml();
        let mut invalid = valid.clone();
        invalid.replace_range(..1, "[");
        std::fs::write(&path, invalid).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(temp.0.join("active.txt"), "Broken\n").unwrap();
        assert!(matches!(file.poll(), Some(Err(error)) if error.contains("Broken.toml")));
        assert!(file.poll().is_none());
        assert_eq!(file.accepted, Some(night));
        store.save(&broken, &Config::generic(), false).unwrap();
        set_modified(&path, modified);
        assert!(matches!(file.poll(), Some(Ok(_))));
        assert_eq!(file.accepted, Some(broken));
    }

    #[test]
    fn switching_to_identical_settings_reports_the_new_name() {
        let temp = TempStore::new("identical");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        assert!(file.initial().2.is_none());
        let twin = Name::parse("Twin").unwrap();
        store.create(&twin, &Config::generic_for(BOARD)).unwrap();
        store.select(&twin, Some(BOARD)).unwrap();
        assert!(matches!(file.poll(), Some(Ok((config, _, name))) if config == Config::generic_for(BOARD) && name == twin));
    }

    #[test]
    fn a_replacement_during_validation_invalidates_the_candidate() {
        let dir = TempStore::new("changed-during-parse");
        let path = dir.0.join("selected");
        std::fs::write(&path, "one").unwrap();
        let (_held, before) = open_with_stamp(&path).unwrap();
        assert!(still_current(&path, before));
        let replacement = dir.0.join("new");
        std::fs::write(&replacement, "two").unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(!still_current(&path, before));
    }

    #[test]
    fn selector_stamp_catches_replacement_with_identical_size_and_time() {
        let temp = TempStore::new("selector-stamp");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        assert!(file.initial().2.is_none());
        let modified = std::fs::metadata(store.selector()).unwrap().modified().unwrap();
        let before = file.content_reads;
        assert!(file.poll().is_none());
        assert_eq!(file.content_reads, before);

        let changed = Name::parse("Another").unwrap(); // Same byte length as Default.
        store.create(&changed, &Config::example()).unwrap();
        store.select(&changed, Some(BOARD)).unwrap();
        set_modified(&store.selector(), modified);
        assert!(matches!(file.poll(), Some(Ok((config, _, _))) if config == Config::example()));
        assert_eq!(file.content_reads, before + 2);
        std::fs::write(store.selector(), "???").unwrap();
        assert!(matches!(file.poll(), Some(Err(_))));
        let reads = file.content_reads;
        assert!(file.poll().is_none());
        assert_eq!(file.content_reads, reads);
        assert_eq!(file.accepted.as_ref(), Some(&changed));
        store.select(&Name::default(), Some(BOARD)).unwrap();
        assert!(matches!(file.poll(), Some(Ok((config, _, _))) if config == Config::generic_for(BOARD)));
    }

    #[test]
    fn truncate_and_partial_rewrites_preserve_the_accepted_configuration() {
        let temp = TempStore::new("partial");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        assert!(file.initial().2.is_none());
        let path = store.path(&Name::default());
        for partial in ["", "poll_interval_ms = 1000"] {
            std::fs::write(&path, partial).unwrap();
            assert!(matches!(file.poll(), Some(Err(_))));
            assert!(file.poll().is_none());
        }
        std::fs::write(&path, "channel = []").unwrap();
        assert!(matches!(file.poll(), Some(Ok((c, _, _))) if c.channels.is_empty()));
    }

    #[test]
    fn a_broken_startup_selection_drives_no_headers_and_recovers_after_repair() {
        let temp = TempStore::new("bad-start");
        let store = Configurations::new(temp.0.clone());
        store.initialize(&Config::generic()).unwrap();
        std::fs::write(store.selector(), "Missing").unwrap();
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        let (bios, _, error) = file.initial();
        assert!(bios.channels.is_empty());
        assert!(error.unwrap().contains("Missing"));
        store.select(&Name::default(), Some(BOARD)).unwrap();
        assert!(matches!(file.poll(), Some(Ok(_))));
    }

    #[test]
    fn an_unreadable_file_is_retried_and_reported_once() {
        let temp = TempStore::new("unreadable");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        assert!(file.initial().2.is_none());
        let name = Name::default();
        let path = store.path(&name);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        // Make the directory's timestamp differ from the previously loaded file.
        file.seen = None;
        for _ in 1..REPORT_IO_ERROR_AFTER {
            assert!(file.poll().is_none());
        }
        assert!(matches!(file.poll(), Some(Err(_))));
        assert!(file.poll().is_none());
        std::fs::remove_dir(&path).unwrap();
        store.create(&name, &Config::example()).unwrap();
        assert!(matches!(file.poll(), Some(Ok((config, _, _))) if config == Config::example()));
    }

    #[test]
    fn cached_failures_and_unchanged_stamps_are_read_again_later() {
        let temp = TempStore::new("revalidate");
        let store = Configurations::new(temp.0.clone());
        let mut file = ConfigFile::with_store(Some(BOARD), Ok(store.clone()));
        assert!(file.initial().2.is_none());
        let t0 = Instant::now();
        // A refused selector is read again once REVALIDATE_FAILED has passed, stamp unchanged.
        std::fs::write(store.selector(), "???").unwrap();
        assert!(matches!(file.poll_at(t0), Some(Err(_))));
        let reads = file.content_reads;
        assert!(file.poll_at(t0 + Duration::from_secs(1)).is_none());
        assert_eq!(file.content_reads, reads);
        assert!(file.poll_at(t0 + REVALIDATE_FAILED).is_none(), "the same error is not reported twice");
        assert_eq!(file.content_reads, reads + 1);
        store.select(&Name::default(), Some(BOARD)).unwrap();
        assert!(matches!(file.poll_at(t0 + REVALIDATE_FAILED), Some(Ok(_))));

        // A rejected file whose stamp stays the same is read again too.
        let t1 = t0 + Duration::from_secs(60);
        let path = store.path(&Name::default());
        std::fs::write(&path, "[").unwrap();
        assert!(matches!(file.poll_at(t1), Some(Err(_))));
        let reads = file.content_reads;
        assert!(file.poll_at(t1 + Duration::from_secs(1)).is_none());
        assert_eq!(file.content_reads, reads);
        file.poll_at(t1 + REVALIDATE_FAILED);
        assert_eq!(file.content_reads, reads + 1);

        // An accepted file is compared again after REVALIDATE_ACCEPTED; identical content is
        // not applied a second time.
        let t2 = t1 + Duration::from_secs(60);
        store.save(&Name::default(), &Config::example(), false).unwrap();
        assert!(matches!(file.poll_at(t2), Some(Ok(_))));
        let reads = file.content_reads;
        assert!(file.poll_at(t2 + Duration::from_secs(29)).is_none());
        assert_eq!(file.content_reads, reads);
        assert!(file.poll_at(t2 + REVALIDATE_ACCEPTED).is_none());
        assert_eq!(file.content_reads, reads + 1);
    }
}
