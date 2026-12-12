//! Per-user window preferences, independent of the fan engine's config.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use mdshared_app::{backdrop::Backdrop, settings};
use serde::{Deserialize, Serialize};

const DAY: u64 = 24 * 60 * 60;

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    #[serde(with = "backdrop_key")]
    pub backdrop: Backdrop,
    pub automatic_updates: bool,
    /// Start a stopped engine through its logon task when the window opens.
    pub start_engine_on_open: bool,
    last_automatic_check: u64,
    pub place: Option<String>,
    /// The fingerprint of the last failed-update record this user was shown.
    shown_update_failure: String,
    /// The fingerprint of the last PawnIO install record this user was shown.
    shown_pawnio_report: String,
    /// The fingerprint of the last failed-reopen record (`update-relaunch.txt`) this user was
    /// shown. Its own field: sharing the failed update's would show the two in turn forever.
    shown_relaunch_failure: String,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            backdrop: Backdrop::Acrylic,
            automatic_updates: true,
            start_engine_on_open: true,
            last_automatic_check: 0,
            place: None,
            shown_update_failure: String::new(),
            shown_pawnio_report: String::new(),
            shown_relaunch_failure: String::new(),
        }
    }
}

pub fn path() -> Option<PathBuf> {
    let store = fanctl_core::configurations::Configurations::for_user().ok()?;
    Some(store.root().join("window.toml"))
}

impl Preferences {
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_default(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self {
                place: legacy_place(),
                ..Self::default()
            },
            Err(_) => Self::default(),
        }
    }

    /// Whether a failed-update record with this fingerprint is new to this user; it counts as
    /// shown from now on.
    pub fn claim_update_failure(&mut self, fingerprint: &str) -> bool {
        if self.shown_update_failure == fingerprint {
            return false;
        }
        self.shown_update_failure = fingerprint.to_owned();
        true
    }

    /// The same for a failed reopen of the window after an update.
    pub fn claim_relaunch_failure(&mut self, fingerprint: &str) -> bool {
        if self.shown_relaunch_failure == fingerprint {
            return false;
        }
        self.shown_relaunch_failure = fingerprint.to_owned();
        true
    }

    /// The same for the PawnIO helper's install record.
    pub fn claim_pawnio_report(&mut self, fingerprint: &str) -> bool {
        if self.shown_pawnio_report == fingerprint {
            return false;
        }
        self.shown_pawnio_report = fingerprint.to_owned();
        true
    }

    pub fn claim_automatic_check(&mut self, now: u64) -> bool {
        if !self.automatic_updates || now.saturating_sub(self.last_automatic_check) < DAY {
            return false;
        }
        self.last_automatic_check = now;
        true
    }
}

/// Merge changes from separate windows, including the claim for today's automatic check.
pub fn edit<R>(path: &Path, change: impl FnOnce(&mut Preferences) -> R) -> io::Result<R> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut prefs = Preferences::load(path);
    let before = toml::to_string(&prefs).map_err(io::Error::other)?;
    let result = change(&mut prefs);
    let after = toml::to_string(&prefs).map_err(io::Error::other)?;
    if before != after {
        settings::write_atomic(path, &after)?;
    }
    Ok(result)
}

fn legacy_place() -> Option<String> {
    let path = settings::default_settings_path("mdfan")?;
    let text = settings::read(&path).ok()??;
    settings::pairs(&text).find_map(|(key, value)| (key == "place").then(|| value.to_owned()))
}

mod backdrop_key {
    use super::*;

    pub fn serialize<S: serde::Serializer>(value: &Backdrop, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value.key())
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Backdrop, D::Error> {
        let key = String::deserialize(deserializer)?;
        Backdrop::parse(&key).ok_or_else(|| serde::de::Error::custom("unknown window backdrop"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_broken_preferences_have_defaults_and_edits_merge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        assert_eq!(Preferences::load(&path).backdrop, Backdrop::Acrylic);
        fs::write(&path, "automatic_updates = false\nbackdrop = [").unwrap();
        assert!(Preferences::load(&path).automatic_updates);
        edit(&path, |prefs| prefs.backdrop = Backdrop::Mica).unwrap();
        edit(&path, |prefs| prefs.automatic_updates = false).unwrap();
        let prefs = Preferences::load(&path);
        assert_eq!(prefs.backdrop, Backdrop::Mica);
        assert!(!prefs.automatic_updates);
    }

    #[test]
    fn starting_the_engine_on_open_defaults_on_and_its_choice_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        assert!(Preferences::load(&path).start_engine_on_open, "on without a file");
        // A file from a version without the setting keeps the default.
        fs::write(&path, "backdrop = \"off\"\nautomatic_updates = false\n").unwrap();
        assert!(Preferences::load(&path).start_engine_on_open);
        edit(&path, |prefs| prefs.start_engine_on_open = false).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\nstart_engine_on_open = false\n"), "{text}");
        let prefs = Preferences::load(&path);
        assert!(!prefs.start_engine_on_open);
        assert_eq!(prefs.backdrop, Backdrop::Off, "other settings are kept");
        edit(&path, |prefs| prefs.start_engine_on_open = true).unwrap();
        assert!(Preferences::load(&path).start_engine_on_open);
    }

    #[test]
    fn preferences_round_trip_with_their_saved_text_unchanged() {
        let prefs = Preferences {
            backdrop: Backdrop::Mica,
            automatic_updates: false,
            start_engine_on_open: false,
            last_automatic_check: 1_700_000_000,
            place: Some(r"x=10.00;y=20.00;w=800.00;h=600.00;max=0;scale=1.0000;mon=\\.\DISPLAY1".into()),
            shown_update_failure: "a1".into(),
            shown_pawnio_report: "b2".into(),
            shown_relaunch_failure: "c3".into(),
        };
        let text = toml::to_string(&prefs).unwrap();
        // Backslashes in the window place are written as a literal string.
        assert_eq!(
            text,
            "backdrop = \"mica\"\nautomatic_updates = false\nstart_engine_on_open = false\nlast_automatic_check = 1700000000\n\
             place = 'x=10.00;y=20.00;w=800.00;h=600.00;max=0;scale=1.0000;mon=\\\\.\\DISPLAY1'\nshown_update_failure = \"a1\"\n\
             shown_pawnio_report = \"b2\"\nshown_relaunch_failure = \"c3\"\n"
        );
        let back: Preferences = toml::from_str(&text).unwrap();
        assert_eq!(toml::to_string(&back).unwrap(), text);
    }

    #[test]
    fn a_failed_update_record_is_claimed_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        assert!(edit(&path, |prefs| prefs.claim_update_failure("a1")).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_update_failure("a1")).unwrap());
        assert!(edit(&path, |prefs| prefs.claim_update_failure("b2")).unwrap(), "a later failure is new");
        // PawnIO records are claimed separately from mdfan's own.
        assert!(edit(&path, |prefs| prefs.claim_pawnio_report("b2")).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_pawnio_report("b2")).unwrap());
        // And failed reopens separately from both.
        assert!(edit(&path, |prefs| prefs.claim_relaunch_failure("b2")).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_relaunch_failure("b2")).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_update_failure("b2")).unwrap());
    }

    #[test]
    fn a_window_toml_from_before_the_reopen_field_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        fs::write(&path, "backdrop = \"mica\"\nshown_update_failure = \"a1\"\nshown_pawnio_report = \"b2\"\n").unwrap();
        let mut prefs = Preferences::load(&path);
        assert_eq!(prefs.backdrop, Backdrop::Mica);
        assert!(!prefs.claim_update_failure("a1"), "earlier claims are kept");
        assert!(prefs.claim_relaunch_failure("a1"), "the new field starts empty");
    }

    #[test]
    fn automatic_check_is_claimed_once_in_each_24_hour_interval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        let now = DAY * 1000;
        assert!(edit(&path, |prefs| prefs.claim_automatic_check(now)).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_automatic_check(now + DAY - 1)).unwrap());
        assert!(edit(&path, |prefs| prefs.claim_automatic_check(now + DAY)).unwrap());
    }

    #[test]
    fn hourly_polls_while_open_check_once_a_day_and_not_when_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        let start = DAY * 1000 + 17;
        // A window open for three days, polling every hour from its start.
        let checks: Vec<u64> = (0..=72).map(|hour| start + hour * 3600)
            .filter(|&now| edit(&path, |prefs| prefs.claim_automatic_check(now)).unwrap()).collect();
        assert_eq!(checks, [start, start + DAY, start + 2 * DAY, start + 3 * DAY]);
        edit(&path, |prefs| prefs.automatic_updates = false).unwrap();
        assert!(!edit(&path, |prefs| prefs.claim_automatic_check(start + 10 * DAY)).unwrap());
    }
}
