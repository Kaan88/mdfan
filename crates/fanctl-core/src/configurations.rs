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
                if names.len() == 512 { return Err(io::Error::other("more than 512 named configurations")); }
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
        write_atomic(&self.path(name), config.to_toml().as_bytes())
    }

    pub fn save(&self, name: &Name, config: &Config, backup: bool) -> io::Result<()> {
        self.save_snapshot(name, config, backup, None).map(drop)
    }

    /// An expected snapshot of None denotes a file the editor could not read.
    pub fn save_snapshot(&self, name: &Name, config: &Config, backup: bool, expected: Option<Option<&[u8]>>) -> io::Result<Vec<u8>> {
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
        write_atomic(&path, &bytes)?;
        Ok(bytes)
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

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
    let published = written.and_then(|()| fs::rename(&tmp, path));
    if published.is_err() {
        let _ = fs::remove_file(tmp);
    }
    published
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
