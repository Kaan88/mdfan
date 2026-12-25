//! Shared filesystem contract for named configurations.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::board::BoardDescription;
use crate::config::Config;

pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
pub const MAX_SELECTOR_BYTES: u64 = 256;
/// The most configurations a store keeps.
pub const MAX_NAMED: usize = 512;

pub fn read_bounded(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("file exceeds {limit} bytes")));
    }
    Ok(bytes)
}

pub fn read_selector(file: File) -> io::Result<Name> {
    let bytes = read_bounded(file, MAX_SELECTOR_BYTES)?;
    Name::parse(std::str::from_utf8(&bytes).map_err(io::Error::other)?)
}

/// A single Windows filename stem, preserving the user's capitalization.
#[derive(Clone, Debug)]
pub struct Name(String);

impl Name {
    pub fn parse(input: &str) -> io::Result<Self> {
        let name = input.trim();
        let upper = name.to_ascii_uppercase();
        let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (upper.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.as_bytes()[3].is_ascii_digit());
        if name.is_empty()
            || name.len() > 40
            || device
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b' ' | b'-' | b'_'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use 1–40 letters, digits, spaces, hyphens or underscores. Windows device names are reserved.",
            ));
        }
        Ok(Self(name.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Name {
    fn default() -> Self {
        Self("Default".into())
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for Name {}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a compare-and-save wrote.
#[derive(Debug)]
pub struct Saved {
    /// The bytes now in the configuration file.
    pub bytes: Vec<u8>,
    /// File name of a version another program wrote between the comparison and the
    /// replacement, kept in the configs folder. [`Configurations::list`] ignores it.
    pub conflict: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Configurations {
    root: PathBuf,
}

impl Configurations {
    pub fn for_user() -> io::Result<Self> {
        let appdata = std::env::var_os("APPDATA").ok_or_else(|| io::Error::other("No %APPDATA% directory"))?;
        Ok(Self::new(PathBuf::from(appdata).join("mdfan")))
    }

    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, name: &Name) -> PathBuf {
        self.root.join("configs").join(format!("{name}.toml"))
    }

    pub fn selector(&self) -> PathBuf {
        self.root.join("active.txt")
    }

    /// Retain the original legacy file as a backup. Write the selector only after Default
    /// exists, so a later start can safely retry an interrupted migration.
    pub fn initialize(&self, default: &Config) -> io::Result<()> {
        if self.selector().try_exists()? {
            return Ok(());
        }
        let _lock = self.lock()?;
        if !self.selector().try_exists()? {
            let name = Name::default();
            let path = self.path(&name);
            if self.list()?.iter().any(|existing| existing != &name) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "active.txt is missing from an existing configuration store"));
            }
            if !path.try_exists()? {
                let bytes = match File::open(self.root.join("config.toml")).and_then(|file| read_bounded(file, MAX_CONFIG_BYTES)) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => default.to_toml().into_bytes(),
                    Err(e) => return Err(e),
                };
                write_atomic(&path, &bytes)?;
            }
            self.write_selector(&name)?;
        }
        Ok(())
    }

    pub fn active(&self) -> io::Result<Name> {
        read_selector(File::open(self.selector())?)
    }

    pub fn list(&self) -> io::Result<Vec<Name>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.root.join("configs"))? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file()
                && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
                && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                && let Ok(name) = Name::parse(stem)
                && name.as_str() == stem
            {
                if names.len() == MAX_NAMED { return Err(io::Error::other("more than 512 named configurations")); }
                names.push(name);
            }
        }
        names.sort_by_cached_key(|name| name.as_str().to_ascii_lowercase());
        Ok(names)
    }

    pub fn contents(&self, name: &Name) -> io::Result<Vec<u8>> {
        read_bounded(File::open(self.path(name))?, MAX_CONFIG_BYTES)
    }

    pub fn load(&self, name: &Name, board: Option<&BoardDescription>) -> io::Result<Config> {
        read_config(File::open(self.path(name))?, board)
    }

    /// Check before switching through the UI or tray. The engine also validates external edits.
    pub fn select(&self, name: &Name, board: Option<&BoardDescription>) -> io::Result<Config> {
        self.select_snapshot(name, board).map(|(config, _)| config)
    }

    pub fn select_snapshot(&self, name: &Name, board: Option<&BoardDescription>) -> io::Result<(Config, Vec<u8>)> {
        let _lock = self.lock()?;
        let bytes = self.contents(name)?;
        let config = parse_config(&bytes, board)?;
        self.write_selector(name)?;
        Ok((config, bytes))
    }

    pub fn create(&self, name: &Name, config: &Config) -> io::Result<()> {
        let _lock = self.lock()?;
        self.require_available(name)?;
        // One more than `list` reads would make every configuration unreachable.
        if self.list()?.len() >= MAX_NAMED {
            return Err(io::Error::other(format!("There are {MAX_NAMED} configurations already, the most mdfan keeps. Delete one first.")));
        }
        write_atomic(&self.path(name), config.to_toml().as_bytes())
    }

    pub fn save(&self, name: &Name, config: &Config, backup: bool) -> io::Result<()> {
        self.save_snapshot(name, config, backup, None).map(drop)
    }

    /// An expected snapshot of None denotes a file the editor could not read. With a snapshot,
    /// a version another program writes after the comparison is kept beside the configuration
    /// and named in [`Saved::conflict`].
    pub fn save_snapshot(&self, name: &Name, config: &Config, backup: bool, expected: Option<Option<&[u8]>>) -> io::Result<Saved> {
        self.save_snapshot_racing(name, config, backup, expected, || {})
    }

    /// `race` runs after the comparison and before the replacement, for tests.
    fn save_snapshot_racing(
        &self,
        name: &Name,
        config: &Config,
        backup: bool,
        expected: Option<Option<&[u8]>>,
        race: impl FnOnce(),
    ) -> io::Result<Saved> {
        let _lock = self.lock()?;
        let path = self.path(name);
        if let Some(expected) = expected {
            let current = match self.contents(name) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            if current.as_deref() != expected {
                return Err(io::Error::other("This file changed on disk. Revert the draft to load the current file."));
            }
        }
        if backup && path.try_exists()? {
            let bytes = fs::read(&path)?;
            let file_name = format!("{name}.toml.bad");
            let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let backup = path.with_file_name(format!("{file_name}-{}-{id}", std::process::id()));
            write_atomic(&backup, &bytes)?;
        }
        let bytes = config.to_toml().into_bytes();
        let conflict = match expected {
            Some(expected) => replace_preserving(&path, name, &bytes, expected, race)?,
            None => {
                write_atomic(&path, &bytes)?;
                None
            }
        };
        Ok(Saved { bytes, conflict })
    }

    pub fn rename(&self, old: &Name, new: &Name) -> io::Result<()> {
        let _lock = self.lock()?;
        if old.as_str() == new.as_str() {
            return Ok(());
        }
        let old_path = self.path(old);
        let new_path = self.path(new);
        let active = self.active()? == *old;
        if old == new {
            fs::rename(&old_path, &new_path)?;
            if active && let Err(error) = self.write_selector(new) {
                let _ = fs::rename(new_path, old_path);
                return Err(error);
            }
            return Ok(());
        }
        self.require_available(new)?;
        if active {
            // Keep the old file available until the new selector is committed.
            write_atomic(&new_path, &fs::read(&old_path)?)?;
            if let Err(error) = self.write_selector(new) {
                let _ = fs::remove_file(&new_path);
                return Err(error);
            }
            fs::remove_file(old_path).map_err(|error| {
                io::Error::other(format!(
                    "Switched to {new}, but could not remove the old {old} file: {error}"
                ))
            })
        } else {
            fs::rename(old_path, new_path)
        }
    }

    pub fn delete(&self, name: &Name) -> io::Result<()> {
        let _lock = self.lock()?;
        if self.active()? == *name {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The active configuration cannot be deleted.",
            ));
        }
        fs::remove_file(self.path(name))
    }

    fn require_available(&self, name: &Name) -> io::Result<()> {
        if self.list()?.contains(name) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A configuration already has that name.",
            ));
        }
        Ok(())
    }

    fn write_selector(&self, name: &Name) -> io::Result<()> {
        write_atomic(&self.selector(), format!("{name}\n").as_bytes())
    }

    /// Serializes mdfan writers across the tray and window. The OS releases it on process exit.
    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(self.root.join("configs"))?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("configurations.lock"))?;
        file.try_lock()
            .map_err(|e| io::Error::other(format!("Configurations are busy: {e}")))?;
        Ok(file)
    }
}

/// The lock that a program holds while it reads, changes and writes a file of measurements in
/// `root`: more than one may have a result to add. Each does so within milliseconds.
pub(crate) fn lock_measurements(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let file = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(root.join("measurements.lock"))?;
    for _ in 0..100 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    Err(io::Error::other("another mdfan program keeps the measurements locked"))
}

/// Parse and validate an open file. The engine uses the same handle to check for changes.
pub fn read_config(file: File, board: Option<&BoardDescription>) -> io::Result<Config> {
    let bytes = read_bounded(file, MAX_CONFIG_BYTES)?;
    parse_config(&bytes, board)
}

pub fn parse_config(bytes: &[u8], board: Option<&BoardDescription>) -> io::Result<Config> {
    let text = std::str::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Config::from_toml_for_board(text, board).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` to a new file beside `path` and flush it. The temporary name has no `.toml`
/// extension, so `list` never shows it.
fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let (tmp, mut file) = loop {
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{id}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    match written {
        Ok(()) => Ok(tmp),
        Err(error) => {
            let _ = fs::remove_file(tmp);
            Err(error)
        }
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = write_temp(path, bytes)?;
    let published = fs::rename(&tmp, path);
    if published.is_err() {
        let _ = fs::remove_file(tmp);
    }
    published
}

/// Replace a configuration without losing a version another program wrote after the caller
/// compared the file with `expected`. The current file is moved aside under a conflict name,
/// then the new file is moved into place. Neither move overwrites, so a file written to either
/// name in between survives. The moved-aside file is deleted when it still holds `expected`;
/// otherwise its name is returned. Each move is a rename, so readers see the old file, no file
/// for a moment, or the new file, never a partial one. The new file keeps the permissions it
/// inherited from the folder, as with a plain rename.
fn replace_preserving(
    path: &Path,
    name: &Name,
    bytes: &[u8],
    expected: Option<&[u8]>,
    race: impl FnOnce(),
) -> io::Result<Option<String>> {
    let tmp = write_temp(path, bytes)?;
    race();
    let result = displace_and_publish(path, name, &tmp, expected);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn displace_and_publish(path: &Path, name: &Name, tmp: &Path, expected: Option<&[u8]>) -> io::Result<Option<String>> {
    let stamp = local_timestamp();
    let mut displaced = None;
    for attempt in 1..=100 {
        // A dot in the stem is not a valid configuration name, so `list` ignores these files.
        let suffix = if attempt == 1 { String::new() } else { format!("-{attempt}") };
        let candidate = path.with_file_name(format!("{name}.conflict-{stamp}{suffix}.toml"));
        match move_no_replace(path, &candidate) {
            Ok(()) => {
                displaced = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break, // nothing to move aside
            Err(e) => return Err(io::Error::new(e.kind(), format!("Could not move {name}.toml aside to replace it: {e}"))),
        }
        if attempt == 100 {
            return Err(io::Error::other(format!("Could not find a free name to move {name}.toml aside")));
        }
    }
    let kept = |displaced: &Path| {
        let same = File::open(displaced)
            .and_then(|file| read_bounded(file, MAX_CONFIG_BYTES))
            .is_ok_and(|bytes| Some(bytes.as_slice()) == expected);
        if same {
            let _ = fs::remove_file(displaced);
            None
        } else {
            displaced.file_name().map(|file| file.to_string_lossy().into_owned())
        }
    };
    if let Err(error) = move_no_replace(tmp, path) {
        let Some(displaced) = displaced else { return Err(error) };
        if error.kind() == io::ErrorKind::AlreadyExists {
            // Another program wrote the name between the two moves. Its file stays.
            let mut message = format!("Another program saved {name}.toml during Apply. Revert the draft to load it.");
            if let Some(file) = kept(&displaced) {
                message.push_str(&format!(" The version before it is kept as {file}."));
            }
            return Err(io::Error::other(message));
        }
        if move_no_replace(&displaced, path).is_ok() {
            return Err(error);
        }
        let file = displaced.file_name().map(|file| file.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(io::Error::new(
            error.kind(),
            format!("Could not save {name}.toml: {error}. The previous file is kept as {file}."),
        ));
    }
    Ok(displaced.and_then(|displaced| kept(&displaced)))
}

/// Rename without replacing an existing destination.
#[cfg(windows)]
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let from: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both are NUL-terminated wide strings that outlive the call. Flags 0: no replace,
    // no copy across volumes.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

#[cfg(windows)]
fn local_timestamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: GetLocalTime only fills the struct.
    let time = unsafe {
        let mut time = std::mem::zeroed();
        GetLocalTime(&mut time);
        time
    };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

#[cfg(not(windows))]
fn local_timestamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestStore(Configurations);

    impl TestStore {
        fn new() -> Self {
            let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(".config-test-{}-{id}", std::process::id()));
            fs::create_dir(&root).unwrap();
            Self(Configurations::new(root))
        }
    }

    impl Drop for TestStore {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0.root).unwrap();
        }
    }

    #[test]
    fn bounded_reads_check_the_actual_stream_length() {
        assert_eq!(read_bounded(&b"1234"[..], 4).unwrap(), b"1234");
        assert_eq!(read_bounded(&b"12345"[..], 4).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn missing_selector_with_multiple_profiles_never_guesses_default() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let custom = Name::parse("BIOS only").unwrap();
        let mut config = Config::generic();
        config.channels.clear();
        store.create(&custom, &config).unwrap();
        store.select(&custom, None).unwrap();
        fs::remove_file(store.selector()).unwrap();
        assert!(store.initialize(&Config::generic()).is_err());
        assert!(!store.selector().exists());
        assert_eq!(store.select(&custom, None).unwrap(), config);
    }

    #[test]
    fn migration_copies_the_legacy_bytes_and_keeps_the_original() {
        let test = TestStore::new();
        let store = &test.0;
        let original = store.root.join("config.toml");
        let text = format!("# keep this comment\n{}", Config::example().to_toml());
        fs::write(&original, &text).unwrap();
        store.initialize(&Config::generic()).unwrap();
        assert_eq!(store.active().unwrap().as_str(), "Default");
        assert_eq!(fs::read_to_string(store.path(&Name::default())).unwrap(), text);
        assert_eq!(fs::read_to_string(original).unwrap(), text);
        store.save(&Name::default(), &Config::generic(), false).unwrap();
        store.initialize(&Config::example()).unwrap();
        assert_eq!(store.load(&Name::default(), None).unwrap(), Config::generic());
    }

    #[test]
    fn switch_validates_and_delete_protects_the_active_name() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let night = Name::parse("Night").unwrap();
        store.create(&night, &Config::example()).unwrap();
        assert!(
            store
                .create(&Name::parse("night").unwrap(), &Config::generic())
                .is_err()
        );
        assert_eq!(store.select(&night, None).unwrap(), Config::example());
        assert_eq!(store.active().unwrap(), night);
        assert!(store.delete(&Name::parse("nIGht").unwrap()).is_err());
        let quiet = Name::parse("Quiet").unwrap();
        store.rename(&night, &quiet).unwrap();
        assert_eq!(store.active().unwrap(), quiet);
        assert!(!store.path(&night).exists());
        let lower = Name::parse("quiet").unwrap();
        store.rename(&quiet, &lower).unwrap();
        assert_eq!(store.active().unwrap().as_str(), "quiet");
        assert!(store.list().unwrap().iter().any(|name| name.as_str() == "quiet"));
        let broken = Name::parse("Broken").unwrap();
        fs::write(store.path(&broken), "not toml").unwrap();
        assert!(store.select(&broken, None).is_err());
        assert_eq!(store.active().unwrap(), quiet);
        store.delete(&broken).unwrap();
        assert!(!store.path(&broken).exists());
    }

    fn config_dir_entries(store: &Configurations) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(store.root.join("configs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn apply_without_interference_leaves_no_conflict_file() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let name = Name::default();
        let before = store.contents(&name).unwrap();
        let saved = store.save_snapshot(&name, &Config::example(), false, Some(Some(&before))).unwrap();
        assert!(saved.conflict.is_none());
        assert_eq!(store.contents(&name).unwrap(), saved.bytes);
        assert_eq!(config_dir_entries(store), ["Default.toml"]);
        // A file that did not exist when compared is created the same way.
        let new = Name::parse("New").unwrap();
        assert!(store.save_snapshot(&new, &Config::generic(), false, Some(None)).unwrap().conflict.is_none());
        assert_eq!(config_dir_entries(store), ["Default.toml", "New.toml"]);
    }

    #[test]
    fn an_external_edit_during_apply_is_kept_under_a_conflict_name_and_not_listed() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let name = Name::default();
        let path = store.path(&name);
        let listed = store.list().unwrap();
        // An editor that rewrites the file in place, then one that renames a new file over it.
        type Edit = fn(&Path, &[u8]);
        let edits: [(&[u8], Edit); 2] = [
            (b"# rewritten in place\n", |path, bytes| fs::write(path, bytes).unwrap()),
            (b"# replaced by rename\n", |path, bytes| {
                let other = path.with_file_name("editor-save.tmp");
                fs::write(&other, bytes).unwrap();
                fs::rename(other, path).unwrap();
            }),
        ];
        let mut kept = Vec::new();
        for (external, edit) in edits {
            let before = store.contents(&name).unwrap();
            let saved = store
                .save_snapshot_racing(&name, &Config::example(), false, Some(Some(&before)), || edit(&path, external))
                .unwrap();
            let conflict = saved.conflict.expect("the displaced edit is reported");
            assert!(conflict.starts_with("Default.conflict-") && conflict.ends_with(".toml"), "{conflict}");
            assert_eq!(fs::read(store.root.join("configs").join(&conflict)).unwrap(), external);
            assert_eq!(store.contents(&name).unwrap(), saved.bytes, "the Apply stays in effect");
            assert!(!kept.contains(&conflict), "a second conflict gets its own name");
            kept.push(conflict);
        }
        assert_eq!(store.list().unwrap(), listed);
        let mut expected = kept.clone();
        expected.push("Default.toml".into());
        expected.sort();
        assert_eq!(config_dir_entries(store), expected);
        for file in &kept {
            assert!(Name::parse(Path::new(file).file_stem().unwrap().to_str().unwrap()).is_err());
        }
        // A rename or create still treats the name as free of the conflict files.
        store.create(&Name::parse("Night").unwrap(), &Config::generic()).unwrap();
        assert_eq!(store.list().unwrap().len(), listed.len() + 1);
    }

    #[test]
    fn a_file_deleted_during_apply_is_recreated_without_a_conflict() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let name = Name::default();
        let path = store.path(&name);
        let before = store.contents(&name).unwrap();
        let saved = store
            .save_snapshot_racing(&name, &Config::example(), false, Some(Some(&before)), || fs::remove_file(&path).unwrap())
            .unwrap();
        assert!(saved.conflict.is_none());
        assert_eq!(store.load(&name, None).unwrap(), Config::example());
        assert_eq!(config_dir_entries(store), ["Default.toml"]);
    }

    #[test]
    fn a_name_written_between_the_two_moves_is_never_overwritten() {
        let test = TestStore::new();
        let store = &test.0;
        store.initialize(&Config::generic()).unwrap();
        let name = Name::default();
        let path = store.path(&name);
        let before = store.contents(&name).unwrap();
        let tmp = write_temp(&path, b"new").unwrap();
        // Simulate the first move, then another program creating the name.
        let aside = path.with_file_name("aside");
        fs::rename(&path, &aside).unwrap();
        fs::write(&path, b"# other program").unwrap();
        assert_eq!(move_no_replace(&tmp, &path).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"# other program");
        assert_eq!(fs::read(&aside).unwrap(), before);
        fs::remove_file(tmp).unwrap();
        fs::remove_file(aside).unwrap();
    }

    #[test]
    fn names_cannot_escape_the_directory_or_use_windows_device_names() {
        for invalid in [
            "", "../Other", "a/b", "C:\\a", "NUL", "com1 ", "LPT9", "a.", "a\nb", "a:b",
        ] {
            assert!(Name::parse(invalid).is_err(), "{invalid:?}");
        }
        assert_eq!(Name::parse("  Night-mode 2  ").unwrap().as_str(), "Night-mode 2");
    }
}
