//! Find my fans collects decisions over a copy of the pending config.

use std::time::{Duration, Instant};

use fanctl_core::board::{Header, HeaderRole};
use fanctl_core::config::{Config, SOURCE_CPU_PACKAGE};
use fanctl_core::control::IDENTIFY_SECONDS;
use fanctl_core::status::ChannelStatus;

use crate::logic;

pub const TITLE: &str = "Find my fans";
const CASE: &str = "Case";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Ready,
    Testing { until: Instant, baseline: Option<u16>, peak: Option<u16>, seconds: Option<u8> },
    Answer { tach: bool },
    Assign { tach: bool },
    Summary,
}

pub struct Wizard {
    pub index: usize,
    pub headers: &'static [Header],
    pub step: Step,
    pub draft: Config,
    pub error: Option<String>,
    pub created_case: bool,
}

impl Wizard {
    pub fn new(headers: &'static [Header], draft: Config) -> Self {
        debug_assert!(!headers.is_empty());
        Self { index: 0, headers, step: Step::Ready, draft, error: None, created_case: false }
    }

    pub fn begin(&mut self, now: Instant, baseline: Option<u16>) {
        if self.step == Step::Ready {
            self.error = None;
            self.step = Step::Testing {
                until: now + Duration::from_secs(u64::from(IDENTIFY_SECONDS) + 5),
                baseline, peak: None, seconds: None,
            };
        }
    }

    pub fn observe(&mut self, now: Instant, reading: Option<ChannelStatus>) {
        let Step::Testing { until, baseline, peak, seconds } = self.step else { return };
        if now >= until {
            self.interrupted("The engine did not confirm Identify. Try again when it is ready.");
            return;
        }
        if let Some(reading) = reading
            && (reading.identify_seconds() > 0 || seconds.is_some())
        {
            let rpm = (reading.rpm_valid == 1).then_some(reading.rpm);
            let peak = peak.max(rpm);
            if reading.identify_seconds() == 0 {
                let tach = self.headers[self.index].has_tach
                    && (baseline.max(peak).is_some_and(|rpm| rpm > 0)
                        || logic::channel_of(&self.draft, self.index).is_some_and(|c| c.tach));
                self.step = Step::Answer { tach };
            } else {
                self.step = Step::Testing { until, baseline, peak, seconds: Some(reading.identify_seconds()) };
            }
        }
    }

    pub fn interrupted(&mut self, reason: &str) {
        self.step = Step::Ready;
        self.error = Some(reason.into());
    }

    pub fn yes(&mut self) {
        if let Step::Answer { tach } = self.step {
            self.step = Step::Assign { tach };
        }
    }

    pub fn no(&mut self) {
        if matches!(self.step, Step::Answer { .. }) {
            self.draft.ungroup(self.index as u8);
            let channel = self.channel_mut();
            channel.profile = None;
            self.advance();
        }
    }

    pub fn toggle_tach(&mut self) {
        if let Step::Assign { tach } = self.step
            && self.headers[self.index].has_tach
        {
            self.step = Step::Assign { tach: !tach };
        }
    }

    pub fn dual_purpose(&self) -> bool {
        self.headers.get(self.index).is_some_and(|h| h.role == HeaderRole::FanOrPump)
    }

    fn assigned_header(&self) -> Header {
        self.headers[self.index].configured(logic::channel_of(&self.draft, self.index))
    }

    pub fn toggle_case_fan(&mut self) {
        if self.dual_purpose() && matches!(self.step, Step::Assign { .. }) {
            let channel = self.channel_mut();
            channel.case_fan = !channel.case_fan;
        }
    }

    pub fn offers_case(&self) -> bool {
        self.assigned_header().role == HeaderRole::System
            && !self.draft.profiles.iter().any(|profile| profile.name.eq_ignore_ascii_case(CASE))
    }

    /// The list starts with BIOS, followed by the profiles and, optionally, Create Case.
    pub fn profiles(&self) -> (Vec<(usize, String)>, usize) {
        let role = match self.assigned_header().role {
            HeaderRole::Cpu => "CPU",
            HeaderRole::Pump | HeaderRole::FanOrPump => "Pump",
            HeaderRole::System => CASE,
        };
        // Profile references are case-sensitive: an existing assignment matches exactly. Only
        // the role suggestion for an unassigned header ignores case.
        let exact = |name: &str| self.draft.profiles.iter().position(|p| p.name == name);
        let suggested = |name: &str| self.draft.profiles.iter().position(|p| p.name.eq_ignore_ascii_case(name));
        let existing = logic::channel_of(&self.draft, self.index).and_then(|c| self.draft.profile_for(c).map(String::as_str));
        let default = match existing {
            Some(name) => exact(name),
            None => suggested(role),
        }.map_or(0, |i| i + 1);
        let mut options = vec![(0, "BIOS control".into())];
        options.extend(self.draft.profiles.iter().enumerate().map(|(i, p)| (i + 1, p.name.clone())));
        if self.offers_case() {
            options.push((options.len(), "Create Case profile".into()));
        }
        (options, default)
    }

    pub fn assign(&mut self, name: &str, choice: usize) {
        let Step::Assign { tach } = self.step else { return };
        let name = name.trim();
        if name.is_empty() || name.len() > fanctl_core::config::MAX_NAME_LEN {
            self.error = Some("Enter a name of up to 31 bytes.".into());
            return;
        }
        if choice == self.draft.profiles.len() + 1 && self.offers_case() {
            let mut profile = Config::example().profiles.into_iter().find(|p| p.name == CASE).unwrap();
            // The example's Case Temp reads GPU temperature. CPU package works on boards
            // that have no GPU reading and requires no extra sensors in the user's config.
            profile.sensor = SOURCE_CPU_PACKAGE.into();
            self.draft.profiles.push(profile);
            self.created_case = true;
        }
        let profile = choice.checked_sub(1).and_then(|i| self.draft.profiles.get(i)).map(|p| p.name.clone());
        let floor = self.assigned_header().min_duty();
        if floor > 0 || logic::channel_of(&self.draft, self.index).is_some_and(|c| self.draft.profile_for(c) != profile.as_ref()) {
            self.draft.ungroup(self.index as u8);
        }
        let grouped = self.draft.fan_group(self.index as u8).is_some();
        let channel = self.channel_mut();
        if profile.is_some() { channel.min_duty = channel.min_duty.max(floor); }
        channel.name = name.into();
        if !grouped { channel.profile = profile; }
        channel.tach = tach;
        self.advance();
    }

    fn channel_mut(&mut self) -> &mut fanctl_core::config::Channel {
        self.draft.channels.iter_mut().find(|c| usize::from(c.index) == self.index)
            .expect("the wizard receives one channel per board header")
    }

    fn advance(&mut self) {
        self.index += 1;
        self.error = None;
        self.step = if self.index == self.headers.len() { Step::Summary } else { Step::Ready };
    }

    pub fn summary(&self) -> impl Iterator<Item = (&str, &str, &str, bool, u8)> {
        self.headers.iter().enumerate().filter_map(|(i, header)| {
            let fan = logic::channel_of(&self.draft, i)?;
            Some((header.name, fan.name.as_str(), self.draft.profile_for(fan).map_or("BIOS control",String::as_str), fan.tach, fan.min_duty))
        })
    }
}

#[cfg(test)]
mod tests {
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI;
    use fanctl_core::status::StatusBlock;
    use super::*;

    fn complete_test(wizard: &mut Wizard, baseline: u16, during: u16) {
        let now = Instant::now();
        wizard.begin(now, Some(baseline));
        let mut status = StatusBlock::default().channels[0];
        status.rpm_valid = 1;
        status.identify = 5;
        status.rpm = baseline;
        wizard.observe(now, Some(status));
        status.identify = 0;
        status.rpm = during;
        wizard.observe(now + IDENTIFY_DURATION, Some(status));
    }

    const IDENTIFY_DURATION: Duration = Duration::from_secs(5);

    #[test]
    fn only_dual_purpose_headers_accept_an_explicit_case_fan() {
        let board = fanctl_core::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        let mut cfg = Config::generic_for(board);
        cfg.channels[3].profile = None;
        cfg.channels[3].min_duty = 0;
        let mut w = Wizard::new(board.headers, cfg);
        w.index = 3;
        w.step = Step::Assign { tach: true };
        assert_eq!(w.assigned_header().min_duty(), 50);
        w.toggle_case_fan();
        assert_eq!(w.assigned_header().min_duty(), 0);
        w.assign("Side", 3);
        assert_eq!(w.draft.channels[3].min_duty, 0);
        let text = w.draft.to_toml();
        let loaded = Config::from_toml_for_board(&text, Some(board)).unwrap();
        assert!(loaded.channels[3].case_fan);
        w.index = 3;
        w.step = Step::Assign { tach: true };
        w.toggle_case_fan();
        w.assign("Pump", 2);
        assert_eq!(w.draft.channels[3].min_duty, 50);
        let mut fixed = Config::generic_for(MSI_MPG_Z790_CARBON_WIFI);
        fixed.channels[1].case_fan = true;
        assert!(fixed.validate_for_board(Some(MSI_MPG_Z790_CARBON_WIFI)).is_err());
        assert_eq!(MSI_MPG_Z790_CARBON_WIFI.headers[1].configured(Some(&fixed.channels[1])).min_duty(), 50);
    }

    #[test]
    fn walks_every_header_and_builds_a_pending_config() {
        let board = MSI_MPG_Z790_CARBON_WIFI;
        let mut saved = Config::generic_for(board);
        saved.profiles.retain(|profile| profile.name != CASE);
        let mut wizard = Wizard::new(board.headers, saved.clone());
        complete_test(&mut wizard, 500, 1100);
        wizard.yes();
        assert_eq!(wizard.step, Step::Assign { tach: true });
        assert_eq!(wizard.profiles().1, 1);
        wizard.assign("CPU cooler", 1);
        wizard.draft.channels[1].min_duty = 0;
        wizard.draft.channels[1].tach = false;
        complete_test(&mut wizard, 800, 800);
        wizard.yes();
        assert_eq!(wizard.step, Step::Assign { tach: true });
        assert_eq!(wizard.profiles().1, 2);
        wizard.toggle_tach();
        assert_eq!(wizard.step, Step::Assign { tach: false });
        wizard.toggle_tach();
        wizard.assign("Pump", 2);
        assert_eq!(wizard.summary().nth(1).unwrap().4, 50);
        complete_test(&mut wizard, 0, 1200);
        wizard.yes();
        let (options, default) = wizard.profiles();
        assert_eq!(default, 0);
        assert_eq!(options.last().unwrap().1, "Create Case profile");
        wizard.assign("Rear", options.last().unwrap().0);
        for _ in 3..board.headers.len() {
            complete_test(&mut wizard, 0, 0);
            wizard.no();
        }
        assert_eq!(wizard.step, Step::Summary);
        assert_eq!(wizard.summary().count(), board.headers.len());
        assert_eq!(wizard.draft.channels[2].profile.as_deref(), Some(CASE));
        assert_eq!(wizard.draft.profiles[2].speed_profile, Config::example().profiles[2].speed_profile);
        assert_eq!(wizard.draft.profiles[2].sensor, SOURCE_CPU_PACKAGE);
        assert!(wizard.draft.validate_for_board(Some(board)).is_ok());
        assert_ne!(wizard.draft, saved);
        assert_eq!(saved.channels[2].profile, None);
    }

    #[test]
    fn an_existing_assignment_is_offered_by_its_exact_case_sensitive_name() {
        let board = MSI_MPG_Z790_CARBON_WIFI;
        let mut config = Config::example();
        let mut upper = config.profiles[2].clone();
        upper.name = "Quiet".into();
        let mut lower = config.profiles[2].clone();
        lower.name = "quiet".into();
        lower.speed_profile[0].1 = 15;
        config.profiles.insert(0, upper);
        config.profiles.insert(1, lower);
        config.channels[0].profile = Some("quiet".into());
        let mut wizard = Wizard::new(board.headers, config);
        complete_test(&mut wizard, 500, 1100);
        wizard.yes();
        let (options, default) = wizard.profiles();
        assert_eq!(options[default].1, "quiet");
    }

    #[test]
    fn wants_a_confirmed_spin_and_no_leaves_an_assigned_header_on_bios() {
        let board = MSI_MPG_Z790_CARBON_WIFI;
        let mut wizard = Wizard::new(board.headers, Config::example());
        let now = Instant::now();
        wizard.begin(now, None);
        wizard.observe(now + Duration::from_secs(10), None);
        assert_eq!(wizard.step, Step::Ready);
        assert!(wizard.error.is_some());
        wizard.no();
        assert_eq!(wizard.index, 0);
        complete_test(&mut wizard, 0, 0);
        wizard.no();
        assert_eq!(wizard.index, 1);
        assert!(wizard.draft.channels[0].profile.is_none());
    }
}
