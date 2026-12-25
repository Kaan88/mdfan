//! Per-user window preferences, independent of the fan engine's config.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use fanctl_core::control::{UPDATE_KNOWN, UPDATE_NEW, UPDATE_NONE};
use mdshared_app::{backdrop::Backdrop, settings, update::Version};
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
    /// The last check made for the tray. Apart from the window's, which also covers PawnIO.
    last_tray_check: u64,
    /// The version that check found, empty for none, and the one the tray announced last.
    available_update: String,
    announced_update: String,
    /// A TOML table, so it stays after every plain value. Not `tuning`, where 0.4.0 and 0.5.0
    /// kept the choices for AI tuning: they were made for runs of minutes, not hours.
    #[serde(rename = "tune_fans", deserialize_with = "tuning_or_default")]
    pub tuning: Tuning,
}

/// What Tune fans runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Tuning {
    pub rust_build: bool,
    pub cpu_render: bool,
    pub gpu_render: bool,
    pub combined: bool,
    /// Fans are not slowed further once the CPU or the GPU reaches this.
    pub step_limit_c: u16,
}

/// The lowest and highest step limit of Tune fans. The engine ends every hold at 100 °C.
pub const STEP_LIMITS: (u16, u16) = (70, 99);

impl Default for Tuning {
    fn default() -> Self {
        // One load that heats the CPU and one that heats the GPU. Each takes about an hour.
        Self {
            rust_build: false,
            cpu_render: true,
            gpu_render: true,
            combined: false,
            step_limit_c: fanctl_core::cooling_map::DEFAULT_LIMIT_C as u16,
        }
    }
}

impl Tuning {
    /// Which loads are chosen, in the order they run.
    pub fn loads(&self) -> [bool; 4] {
        [self.rust_build, self.cpu_render, self.gpu_render, self.combined]
    }

    /// With load `i` chosen or not chosen any more; `None` when no load would be left.
    pub fn toggled(mut self, i: usize) -> Option<Self> {
        let load = [&mut self.rust_build, &mut self.cpu_render, &mut self.gpu_render, &mut self.combined].into_iter().nth(i)?;
        *load = !*load;
        self.loads().contains(&true).then_some(self)
    }

    /// A hand-edited file cannot produce an empty run or a limit the engine never reaches.
    fn clamped(mut self) -> Self {
        self.step_limit_c = self.step_limit_c.clamp(STEP_LIMITS.0, STEP_LIMITS.1);
        if !self.loads().contains(&true) {
            self.cpu_render = true;
        }
        self
    }
}

/// A value this version cannot read resets these options, not the window's other preferences.
fn tuning_or_default<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Tuning, D::Error> {
    Ok(toml::Value::deserialize(deserializer).ok().and_then(|value| value.try_into().ok()).unwrap_or_default())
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
            last_tray_check: 0,
            available_update: String::new(),
            announced_update: String::new(),
            tuning: Tuning::default(),
        }
    }
}

/// Also true for a check in the future: the clock was wrong then and has been set back.
fn day_passed(last: u64, now: u64) -> bool {
    now < last || now - last >= DAY
}

/// Whether the file can be read as it is, or does not exist yet. [`Preferences::load`] gives
/// defaults for one that cannot, which nobody chose.
pub fn intact(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Preferences>(&text).is_ok(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

pub fn path() -> Option<PathBuf> {
    let store = fanctl_core::configurations::Configurations::for_user().ok()?;
    Some(store.root().join("window.toml"))
}

impl Preferences {
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => {
                let mut prefs: Self = toml::from_str(&text).unwrap_or_default();
                prefs.tuning = prefs.tuning.clamped();
                prefs
            }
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
        if !self.automatic_updates || !day_passed(self.last_automatic_check, now) {
            return false;
        }
        self.last_automatic_check = now;
        true
    }

    pub fn tray_check_due(&self, now: u64) -> bool {
        self.automatic_updates && day_passed(self.last_tray_check, now)
    }

    /// Called only after a check that worked, so a failed one is tried again at the next poll.
    pub fn record_tray_check(&mut self, now: u64, found: Option<String>) {
        self.last_tray_check = now;
        self.available_update = found.unwrap_or_default();
    }

    /// Whether the tray's check found a version newer than `current`.
    pub fn update_waiting(&self, current: &Version) -> bool {
        self.automatic_updates && Version::parse(&self.available_update).is_ok_and(|found| found > *current)
    }

    /// The tray's answer for `current`. Each version is new only once.
    pub fn claim_update_notice(&mut self, current: &Version) -> u8 {
        if !self.update_waiting(current) {
            UPDATE_NONE
        } else if self.announced_update == self.available_update {
            UPDATE_KNOWN
        } else {
            self.announced_update.clone_from(&self.available_update);
            UPDATE_NEW
        }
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
            last_tray_check: 1_700_000_001,
            available_update: "1.2.3".into(),
            announced_update: "1.2.2".into(),
            tuning: Tuning { combined: true, step_limit_c: 85, ..Tuning::default() },
        };
        let text = toml::to_string(&prefs).unwrap();
        // Backslashes in the window place are written as a literal string.
        assert_eq!(
            text,
            "backdrop = \"mica\"\nautomatic_updates = false\nstart_engine_on_open = false\nlast_automatic_check = 1700000000\n\
             place = 'x=10.00;y=20.00;w=800.00;h=600.00;max=0;scale=1.0000;mon=\\\\.\\DISPLAY1'\nshown_update_failure = \"a1\"\n\
             shown_pawnio_report = \"b2\"\nshown_relaunch_failure = \"c3\"\n\
             last_tray_check = 1700000001\navailable_update = \"1.2.3\"\nannounced_update = \"1.2.2\"\n\n\
             [tune_fans]\nrust_build = false\ncpu_render = true\ngpu_render = true\ncombined = true\n\
             step_limit_c = 85\n"
        );
        let back: Preferences = toml::from_str(&text).unwrap();
        assert_eq!(toml::to_string(&back).unwrap(), text);
    }

    #[test]
    fn tuning_options_have_defaults_and_hand_edits_stay_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        fs::write(&path, "backdrop = \"mica\"\n").unwrap();
        assert_eq!(Preferences::load(&path).tuning.loads(), [false, true, true, false]);
        // The choices a 0.5.0 file has for AI tuning do not count here.
        let text = "backdrop = \"mica\"\n[tuning]\nrust_build = true\ncpu_render = true\ngpu_render = true\ncombined = true\n\
             warmup_seconds = 70000\nmeasure_seconds = 180\ncooldown_seconds = 30\ncpu_limit_c = 95\ngpu_limit_c = 0\n";
        fs::write(&path, text).unwrap();
        assert_eq!((Preferences::load(&path).tuning, Preferences::load(&path).backdrop), (Tuning::default(), Backdrop::Mica));
        fs::write(&path, "[tune_fans]\nrust_build = false\ncpu_render = false\ngpu_render = false\ncombined = false\nstep_limit_c = 20\n").unwrap();
        let tuning = Preferences::load(&path).tuning;
        assert_eq!((tuning.loads(), tuning.step_limit_c), ([false, true, false, false], STEP_LIMITS.0));
        assert_eq!(tuning.toggled(1), None, "one load stays");
        assert_eq!(tuning.toggled(3).unwrap().loads(), [false, true, false, true]);
    }

    #[test]
    fn a_bad_tuning_value_resets_only_the_tuning_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        for bad in [
            "[tune_fans]\nstep_limit_c = 70000\n",
            "[tune_fans]\nstep_limit_c = -1\n",
            "[tune_fans]\nstep_limit_c = 99999999999999999999\n",
            "[tune_fans]\nrust_build = \"no\"\n",
            "tune_fans = 3\n",
        ] {
            fs::write(&path, format!("backdrop = \"mica\"\nautomatic_updates = false\nshown_update_failure = \"a1\"\n{bad}")).unwrap();
            let prefs = Preferences::load(&path);
            assert_eq!(prefs.backdrop, Backdrop::Mica, "{bad}");
            assert!(!prefs.automatic_updates, "{bad}");
            assert_eq!(prefs.shown_update_failure, "a1", "{bad}");
            assert_eq!(prefs.tuning, Tuning::default(), "{bad}");
        }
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
        // The clock was ahead at the last check and is right again.
        assert!(edit(&path, |prefs| prefs.claim_automatic_check(now)).unwrap());
        assert!(!edit(&path, |prefs| prefs.claim_automatic_check(now + 1)).unwrap());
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
