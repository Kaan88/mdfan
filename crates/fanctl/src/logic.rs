//! The pure logic of the window: what each page shows and what each edit means, worked out from
//! the config and the status block. No painter, no window and no clock (the time comes in as an
//! argument), so every rule of the interface is testable here.
//!
//! The window keeps one model of the Overview, built from these functions, and draws it; a tick
//! rebuilds the model, compares it with the old one and asks for the redraw of what differs.
//! Nothing here talks to the engine or reads a file.

use std::collections::VecDeque;

use fanctl_core::board::{BoardDescription, Header, HeaderRole};
use fanctl_core::config::{
    CHANNEL_COUNT, Channel, Config, CustomSensor, Function, FunctionKind, MixFunction,
    PUMP_MIN_DUTY, SensorKind, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, named_revision,
};
use fanctl_core::control::IDENTIFY_SECONDS;
use fanctl_core::status::{EngineState, StatusBlock};
use mdshared_ui::controls::display::StatusTone;
use mdshared_ui::gfx::Rect;
use mdshared_ui::infobar::{ActionKind, Severity};

/// How long the window trusts the engine's last tick, at least, in ms. A block older than the
/// greater of this and three of the engine's poll intervals is stale: a tick may be late by
/// whole intervals by design (the config allows a 5 s poll, as long as this grace), and a fixed
/// 5 s would flap the Overview to "engine not running" between its own ticks.
pub const STALE_MS: u64 = 5000;

/// Readings kept for the sparklines: two minutes at one poll a second.
pub const HISTORY: usize = 120;

/// The host reports a wheel turn as notches times this many logical px.
pub const WHEEL_LINE: f32 = 48.0;

// ---- the window's grid ------------------------------------------------------------------------

/// The window's size (logical px).
pub const W: f32 = 1100.0;
pub const H: f32 = 720.0;
/// The smallest window the host allows.
pub const MIN_W: f32 = 860.0;
pub const MIN_H: f32 = 600.0;
/// The title row, the navigation rail, the footer strip and a page's padding.
pub const TITLE: f32 = 48.0;
pub const RAIL: f32 = 200.0;
pub const FOOTER: f32 = 56.0;
pub const PAD: f32 = 24.0;

/// The card a page is drawn on: from the rail's edge and under the title row to the window's
/// edges. Its right and bottom corners run off the window, so only the top-left one is round.
pub fn content_rect(w: f32, h: f32) -> Rect {
    Rect::new(RAIL, TITLE, (w - RAIL).max(0.0), (h - TITLE).max(0.0))
}

/// A page's own width: the card less a padding on each side.
pub fn page_width(w: f32) -> f32 {
    (w - RAIL - 2.0 * PAD).max(0.0)
}

/// The top of the footer strip on a window `h` tall.
pub const fn footer_top(h: f32) -> f32 {
    h - FOOTER
}

/// Whether two rectangles share a pixel.
#[cfg(test)]
pub fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// The smallest rectangle holding both.
pub fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
}

// ---- the pages --------------------------------------------------------------------------------

/// The pages, in the rail's order.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Page {
    Overview,
    Curves,
    Sensors,
    Fans,
    Settings,
}

impl Page {
    pub const ALL: [Page; 5] = [Page::Overview, Page::Curves, Page::Sensors, Page::Fans, Page::Settings];

    /// The page's place in the rail.
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            Page::Overview => "Overview",
            Page::Curves => "Curves",
            Page::Sensors => "Sensors",
            Page::Fans => "Fans",
            Page::Settings => "Settings",
        }
    }

    /// Whether the page edits the config, and so has the Apply/Revert footer.
    pub const fn edits(self) -> bool {
        matches!(self, Page::Curves | Page::Sensors | Page::Fans)
    }
}

/// The name of a header the config lists no entry for.
pub fn spare_name(index: usize) -> String {
    format!("Channel {index}")
}

/// The channel entry of header `index`, or `None` when the config lists none.
pub fn channel_of(config: &Config, index: usize) -> Option<&Channel> {
    config.channels.iter().find(|c| usize::from(c.index) == index)
}

// ---- the engine state -------------------------------------------------------------------------

/// What the window knows of the engine from its status block.
#[derive(Clone, PartialEq, Debug)]
pub enum EngineView {
    /// Driving the fans.
    Running,
    /// Driving the fans on the last good config: the file on disk was refused. The message says
    /// why.
    ConfigError(String),
    /// Running, but the fans are with the BIOS until it resumes. The message says why.
    Paused(String),
    /// Waiting for the first control tick.
    Starting,
    /// The engine runs but could not read the hardware: nothing is controlled.
    Failed(String),
    /// No fresh block: the engine is not running, or it stopped.
    Off,
}

/// The engine state a status block describes. `now_unix_ms` is the wall clock of this call and
/// `poll_interval_ms` the config's poll interval: a block whose last tick is older than
/// [`STALE_MS`] or three intervals, whichever is longer, is `Off`, as is none at all.
pub fn engine_view(status: Option<&StatusBlock>, now_unix_ms: u64, poll_interval_ms: u32) -> EngineView {
    let Some(block) = status else {
        return EngineView::Off;
    };
    let grace = STALE_MS.max(u64::from(poll_interval_ms) * 3);
    if block.unix_ms.abs_diff(now_unix_ms) > grace {
        return EngineView::Off;
    }
    let message = || block.message().trim().to_string();
    match block.state() {
        EngineState::Running => EngineView::Running,
        EngineState::ConfigError => EngineView::ConfigError(message()),
        EngineState::Paused => EngineView::Paused(message()),
        EngineState::Starting => EngineView::Starting,
        EngineState::Failed => EngineView::Failed(message()),
        EngineState::Stopped => EngineView::Off,
    }
}

/// Whether a window that has just opened starts the engine by itself, as its "Start the engine"
/// button would. `enabled`: the "Start the engine when this window opens" setting, for a real
/// window (not the demo or a smoke run). `view`: what the first status poll found, by the same
/// freshness rule as the banner. `update_busy`: an update, Setup or a PawnIO install is running,
/// or this start shows the result of one. `attempted`: this window decided once already, so a
/// later tray Exit is a deliberate stop and stays one.
pub fn auto_start_engine(enabled: bool, view: &EngineView, update_busy: bool, attempted: bool) -> bool {
    enabled && !attempted && !update_busy && *view == EngineView::Off
}

/// Why the engine last stopped, when the block it left behind says: the message of a block whose
/// state is `Stopped`, if it has one.
pub fn stopped_message(status: Option<&StatusBlock>) -> Option<String> {
    let block = status?;
    let message = block.message().trim();
    (block.state() == EngineState::Stopped && !message.is_empty()).then(|| message.to_string())
}

impl EngineView {
    /// The engine is driving the fans, and reading the sensors for them.
    pub fn controlling(&self) -> bool {
        matches!(self, EngineView::Running | EngineView::ConfigError(_))
    }

    /// The engine publishes a fresh block.
    pub fn alive(&self) -> bool {
        !matches!(self, EngineView::Off)
    }

    /// The engine publishes a fresh block and reads the hardware, so the window may show the
    /// live readings it carries: every state but `Failed` (whose engine could not open the
    /// hardware, so its block carries no readings) and `Off`.
    pub fn reading(&self) -> bool {
        !matches!(self, EngineView::Failed(_) | EngineView::Off)
    }

    /// The header's pause button may be used. A starting engine controls nothing yet, but it
    /// takes a pause and then stays off the fans until it is resumed.
    pub fn can_pause(&self) -> bool {
        self.controlling() || matches!(self, EngineView::Starting)
    }

    /// The banner's "Resume" may be used.
    pub fn can_resume(&self) -> bool {
        matches!(self, EngineView::Paused(_))
    }
}

/// How the header says the engine is, as a chip.
#[derive(Clone, PartialEq, Debug)]
pub struct Badge {
    pub label: String,
    pub tone: StatusTone,
}

/// The header's chip for an engine state. `None` with no engine: the banner says it instead.
pub fn badge(view: &EngineView, missing: &[BuiltIn]) -> Option<Badge> {
    let (label, tone) = match view {
        EngineView::Off => return None,
        EngineView::Running if missing.is_empty() => ("Engine running", StatusTone::Success),
        EngineView::Running => ("Running on failsafe", StatusTone::Warning),
        EngineView::ConfigError(_) => ("Config error", StatusTone::Warning),
        EngineView::Paused(_) => ("Paused", StatusTone::Warning),
        EngineView::Starting => ("Starting", StatusTone::Info),
        EngineView::Failed(_) => ("Failed", StatusTone::Error),
    };
    Some(Badge { label: label.to_string(), tone })
}

/// "polling every 1 s": the engine's tick as the header says it.
pub fn poll_text(poll_interval_ms: u32) -> String {
    if poll_interval_ms.is_multiple_of(1000) {
        format!("polling every {} s", poll_interval_ms / 1000)
    } else {
        format!("polling every {poll_interval_ms} ms")
    }
}

// ---- a lost sensor ----------------------------------------------------------------------------

/// The two temperatures read straight from the hardware.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum BuiltIn {
    Cpu,
    Gpu,
}

impl BuiltIn {
    pub const BOTH: [BuiltIn; 2] = [BuiltIn::Cpu, BuiltIn::Gpu];

    /// The config's name of the source.
    pub const fn source(self) -> &'static str {
        match self {
            BuiltIn::Cpu => SOURCE_CPU_PACKAGE,
            BuiltIn::Gpu => SOURCE_GPU_CORE,
        }
    }

    /// How the window names it.
    pub const fn label(self) -> &'static str {
        match self {
            BuiltIn::Cpu => "CPU package",
            BuiltIn::Gpu => "GPU core",
        }
    }

    /// The reading in a status block (NaN when it is missing).
    pub fn value(self, status: &StatusBlock) -> f32 {
        match self {
            BuiltIn::Cpu => status.cpu_package,
            BuiltIn::Gpu => status.gpu_core,
        }
    }

    /// Its place in the window's per-reading tables.
    pub const fn at(self) -> usize {
        self as usize
    }
}

/// The built-in readings a controlling engine reports as missing. Only while the engine drives
/// the fans: at start it waits for the first GPU reading, which is not a loss, and when it is
/// off nothing reports anything.
pub fn missing_builtins(view: &EngineView, status: Option<&StatusBlock>) -> Vec<BuiltIn> {
    let Some(block) = status.filter(|_| view.controlling()) else {
        return Vec::new();
    };
    BuiltIn::BOTH.into_iter().filter(|b| b.value(block).is_nan()).collect()
}

/// The derived sensors (by their place in the config) that read `source`, through other
/// sensors: a mix of an average of `source` is one of them. The answer comes from the config's
/// own sources, so it holds whatever the engine reports for them.
pub fn sensors_reading(config: &Config, source: &str) -> Vec<usize> {
    let sensors = &config.sensors;
    let mut reads = vec![false; sensors.len()];
    // Each pass reaches one sensor further down the chain, so one pass more than there are
    // sensors reaches the end of any chain; a cycle (which the validation refuses) stops adding.
    for _ in 0..=sensors.len() {
        let mut changed = false;
        for (i, sensor) in sensors.iter().enumerate() {
            if reads[i] {
                continue;
            }
            let reads_source = sensor.kind.sources().iter().any(|s| {
                *s == source
                    || sensors
                        .iter()
                        .position(|other| other.name == *s)
                        .is_some_and(|j| reads[j])
            });
            if reads_source {
                reads[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (0..sensors.len()).filter(|&i| reads[i]).collect()
}

/// Whether the sensor at `index` reads `source`, through other sensors.
pub fn sensor_reads(config: &Config, index: usize, source: &str) -> bool {
    index < config.sensors.len() && sensors_reading(config, source).contains(&index)
}

/// Renames the sensor at `index` to `to`, rewriting what reads it by name: the profiles that
/// use it as their input and the mixes that take it as a source. A rename to the same name is
/// no change, and an index past the last sensor does nothing.
pub fn rename_sensor(config: &mut Config, index: usize, to: &str) {
    let Some(old) = config.sensors.get(index).map(|s| s.name.clone()) else {
        return;
    };
    if old == to {
        return;
    }
    for pin in &mut config.tray_sensors {
        if pin.source == old { pin.source = to.to_string(); }
    }
    config.sensors[index].name = to.to_string();
    for profile in &mut config.profiles {
        if !profile.curve.composed() && profile.sensor == old {
            profile.sensor = to.to_string();
        }
    }
    for sensor in &mut config.sensors {
        let sources: &mut [String] = match &mut sensor.kind {
            SensorKind::File { .. } | SensorKind::BoardTemperature { .. } => continue,
            SensorKind::Offset { source, .. } => std::slice::from_mut(source),
            SensorKind::Mix { sources, .. } => sources,
            SensorKind::TimeAverage { source, .. } | SensorKind::ExponentialMovingAvg { source, .. } => std::slice::from_mut(source),
        };
        for source in sources {
            if *source == old { *source = to.to_owned(); }
        }
    }
}

/// The first lost reading that the profile at `index` reads, straight from the hardware or
/// through a derived sensor: the engine counts that reading as 100 °C, so the profile's fans
/// are on the failsafe.
pub fn profile_lost(config: &Config, index: usize, missing: &[BuiltIn]) -> Option<BuiltIn> {
    config.profiles.get(index)?;
    missing.iter().copied().find(|&lost| {
        let sensors = sensors_reading(config, lost.source());
        let mut affected = Vec::new();
        for p in &config.profiles[..=index] {
            if p.sensor == lost.source()
                || sensors.iter().any(|&i| config.sensors[i].name == p.sensor)
                || p.curve.inputs().any(|n| affected.contains(&n))
            {
                affected.push(p.name.as_str());
            }
        }
        affected.contains(&config.profiles[index].name.as_str())
    })
}

/// The profiles the config's channels use, by their place in the config, in header order and
/// once each.
pub fn profiles_in_use(config: &Config) -> Vec<usize> {
    let mut used: Vec<usize> = Vec::new();
    for index in 0..CHANNEL_COUNT {
        let profile = channel_of(config, index)
            .and_then(|channel| config.profile_for(channel).map(String::as_str))
            .and_then(|name| config.profiles.iter().position(|p| p.name == name));
        if let Some(k) = profile
            && !used.contains(&k)
        {
            used.push(k);
        }
    }
    if let Some(k) = config.profiles.iter().position(|p| config.nvidia_profile.as_ref() == Some(&p.name))
        && !used.contains(&k)
    {
        used.push(k);
    }
    used
}

/// A reading and the wall clock (ms) it was seen at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LastReading {
    pub value: f32,
    pub at_ms: u64,
}

/// The last good reading of one source that the window saw.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Watch {
    pub last: Option<LastReading>,
}

impl Watch {
    /// Notes `value` seen at `now_ms`. A missing reading (NaN) notes nothing.
    pub fn observe(&mut self, value: f32, now_ms: u64) {
        if value.is_finite() {
            self.last = Some(LastReading { value, at_ms: now_ms });
        }
    }

    /// How long ago the last good reading was seen, if there was one.
    pub fn ago_ms(&self, now_ms: u64) -> Option<u64> {
        self.last.map(|last| now_ms.saturating_sub(last.at_ms))
    }
}

/// A duration as a person reads it: "42 s", "3 min", "2 h".
pub fn ago_text(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else {
        format!("{} h", s / 3600)
    }
}

// ---- the histories ----------------------------------------------------------------------------

/// The last [`HISTORY`] readings of one sensor, oldest first. A missing reading is a NaN: the
/// sparkline breaks there instead of joining across a gap. Once full, the reading that just left
/// the left edge is kept for one slide in `outgoing`.
#[derive(Clone, PartialEq, Debug)]
pub struct History {
    samples: VecDeque<f32>,
    cap: usize,
    outgoing: Option<f32>,
}

impl History {
    pub fn new(cap: usize) -> History {
        History { samples: VecDeque::with_capacity(cap), cap: cap.max(2), outgoing: None }
    }

    pub fn push(&mut self, value: f32) {
        while self.samples.len() >= self.cap {
            self.outgoing = self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// The reading that most recently left the left edge when the history was already full,
    /// kept so a scrolling sparkline stays continuous at its left edge while sliding.
    pub fn outgoing(&self) -> Option<f32> {
        self.outgoing
    }

    /// The reading at `i` from the oldest (0), whether or not it is a number.
    pub fn at(&self, i: usize) -> Option<f32> {
        self.samples.get(i).copied()
    }

    /// The reading `back` places before the newest (0 is the newest).
    pub fn ago(&self, back: usize) -> Option<f32> {
        self.samples.len().checked_sub(1 + back).and_then(|i| self.samples.get(i).copied())
    }

    /// The newest reading.
    #[cfg(test)]
    pub fn last(&self) -> Option<f32> {
        self.samples.back().copied()
    }

    /// The newest reading less the one `back` places before it, when both are readings (a
    /// missing one in between is no drift).
    pub fn drift(&self, back: usize) -> Option<f32> {
        match (self.ago(0), self.ago(back)) {
            (Some(newest), Some(old)) if newest.is_finite() && old.is_finite() => Some(newest - old),
            _ => None,
        }
    }

    /// The least and greatest reading, padded by 15 % (at least a degree either way), so a flat
    /// line is not drawn as a cliff. `None` with no readings.
    pub fn span(&self) -> Option<(f32, f32)> {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for &v in &self.samples {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if !lo.is_finite() {
            return None;
        }
        let pad = ((hi - lo) * 0.15).max(1.0);
        Some((lo - pad, hi + pad))
    }
}

/// One [`History`] per name: the two hardware readings and every derived sensor the engine
/// reports.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Histories {
    slots: Vec<(String, History)>,
}

impl Histories {
    pub fn new() -> Histories {
        Histories { slots: Vec::new() }
    }

    /// The slot of `name`, made if there is none yet.
    pub fn slot(&mut self, name: &str) -> usize {
        if let Some(i) = self.slots.iter().position(|(n, _)| n == name) {
            return i;
        }
        self.slots.push((name.to_string(), History::new(HISTORY)));
        self.slots.len() - 1
    }

    pub fn get(&self, slot: usize) -> Option<&History> {
        self.slots.get(slot).map(|(_, history)| history)
    }

    pub fn push(&mut self, slot: usize, value: f32) {
        if let Some((_, history)) = self.slots.get_mut(slot) {
            history.push(value);
        }
    }

    /// Forgets the names that are not in `names` (a sensor that was renamed or removed).
    pub fn retain(&mut self, names: &[&str]) {
        self.slots.retain(|(name, _)| names.contains(&name.as_str()));
    }
}

// ---- what the Overview shows ------------------------------------------------------------------

/// A tile whose source is lost.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Loss {
    /// The last reading before the source was lost, if this window saw one.
    pub last: Option<LastReading>,
    /// How long ago that was, if there was one.
    pub ago_ms: Option<u64>,
}

/// One temperature tile: a hardware reading or a derived sensor.
#[derive(Clone, PartialEq, Debug)]
pub struct Tile {
    /// "CPU package", or the sensor's name.
    pub label: String,
    /// "Time average \u{b7} 20 s" for a derived sensor; empty for a hardware reading.
    pub kind: String,
    /// The reading now, when there is one.
    pub value: Option<f32>,
    /// The source is lost while the engine drives the fans with it.
    pub lost: Option<Loss>,
    /// A line under a missing value saying why it is missing; empty beside a reading or a loss.
    pub hint: String,
    /// The lost hardware reading this sensor reads, so the engine counts it as 100 °C.
    pub failsafe: Option<BuiltIn>,
    /// Where the sparkline's readings are, and how many it holds (a new one redraws it).
    pub slot: usize,
    pub samples: usize,
}

/// How fast a fan turns, as a row says it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    Rpm(u16),
    /// The header or its connected fan has no speed signal.
    NoTach,
    /// No valid RPM reading is available.
    None,
}

/// The duty a row shows, and who is writing it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Duty {
    /// The engine drives this header: the duty it wrote this tick (`applied_duty`), in percent.
    Engine(f32),
    /// The BIOS has this header while an engine that reads the hardware is alive (paused, or a
    /// header the config gives no profile): the BIOS's own PWM register (`pwm_raw`), in percent.
    Bios(f32),
    /// Nothing to show: the header is not driven and no engine is publishing readings.
    None,
}

/// The ink family of a row's chip.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowTone {
    Neutral,
    Warn,
    Outline,
}

/// One row of the fan-header card.
#[derive(Clone, PartialEq, Debug)]
pub struct FanRow {
    /// The name the config gives the header.
    pub name: String,
    /// The header's own name on the board.
    pub header: String,
    pub profile: Option<String>,
    /// What drives the header: "Case \u{b7} 68.7 \u{b0}C", "Case \u{b7} failsafe", "Case \u{b7} off",
    /// "BIOS control", or [`RELEASE_PENDING`] while the engine still drives a released header.
    pub chip: String,
    pub tone: RowTone,
    /// The duty the row shows and who writes it: the engine's (`applied_duty`), the BIOS's own
    /// (`pwm_raw`, while the engine is alive but the header is not taken), or none.
    pub duty: Duty,
    pub speed: Speed,
    /// The profile's sensor is lost, so the engine runs this fan on the failsafe.
    pub failsafe: bool,
    /// The engine drives the header, so the row opens the profile on Curves.
    pub clickable: bool,
}

/// The chip of a header the saved config releases while the engine, which has not applied that
/// change yet, still drives it.
pub const RELEASE_PENDING: &str = "BIOS \u{b7} pending";

/// The chip of one fan header: its label and its ink family.
pub fn fan_chip(profile: Option<&str>, driven: bool, failsafe: bool, temp: f32) -> (String, RowTone) {
    let Some(profile) = profile else {
        return ("BIOS control".to_string(), RowTone::Outline);
    };
    if !driven {
        return (format!("{profile} \u{b7} off"), RowTone::Outline);
    }
    if failsafe {
        return (format!("{profile} \u{b7} failsafe"), RowTone::Warn);
    }
    if temp.is_nan() {
        return (format!("{profile} \u{b7} \u{2014}"), RowTone::Neutral);
    }
    (format!("{profile} \u{b7} {temp:.1} \u{b0}C"), RowTone::Neutral)
}

pub fn fan_speed(header: &Header, channel: Option<&Channel>, rpm: Option<u16>) -> Speed {
    if !header.has_speed_signal(channel) {
        Speed::NoTach
    } else {
        rpm.map_or(Speed::None, Speed::Rpm)
    }
}

/// The fan headers as the Overview lists them: names and profiles from the config the engine
/// runs, live cells from the status block. `missing` is [`missing_builtins`]. While an engine
/// that reads the hardware is alive but a header is not on mdfan control (paused, or the config
/// gives it no profile), the row still shows the BIOS's own duty and the live tach — the fans
/// spin, whatever has them. A `Failed` engine that still reads the board (configuration
/// unavailable, recovery needed) is treated the same way through the modes it publishes; with no
/// reading engine (`Off`, or a hardware failure that describes no header) the cells go empty.
pub fn fan_rows(
    config: &Config,
    status: Option<&StatusBlock>,
    view: &EngineView,
    missing: &[BuiltIn],
    headers: &[Header],
) -> Vec<FanRow> {
    let driven = view.controlling();
    let reading = view.reading();
    let count = status.filter(|_| reading).map_or(headers.len(), |block| block.channel_count().min(headers.len()));
    headers.iter().take(count).enumerate()
        .map(|(i, header)| {
            let channel = channel_of(config, i);
            let profile = channel.and_then(|c| config.profile_for(c).map(String::as_str));
            let live = || status.map(|s| &s.channels[i]);
            let taken = driven && live().is_some_and(|c| c.controlled == 1 && c.applied_duty.is_finite());
            let lost = profile
                .and_then(|p| config.profiles.iter().position(|x| x.name == p))
                .is_some_and(|k| profile_lost(config, k, missing).is_some());
            let temp = profile
                .and_then(|p| config.profiles.iter().find(|x| x.name == p))
                .map_or(f32::NAN, |x| status.map_or(f32::NAN, |s| sensor_value(s, &x.sensor)));
            // A fresh Failed block (configuration unavailable, recovery needed) still carries the
            // engine's per-header mode reads: 0 BIOS, 1 manual, 2 unconfirmed. A block without
            // that header (the hardware could not be opened) says nothing about it.
            let sampled = reading || (matches!(view, EngineView::Failed(_)) && status.is_some_and(|s| i < s.channel_count()));
            let (chip, tone) = if !taken && sampled && live().is_some_and(|c| c.manual != 0) {
                (if live().unwrap().manual == 1 { "Manual" } else { "Unconfirmed" }.into(), RowTone::Warn)
            } else if !sampled && profile.is_none() {
                ("Unconfirmed".into(), RowTone::Outline)
            } else if taken && profile.is_none() {
                // The saved config releases this header, but the engine still drives it: the
                // engine has not applied that change yet, so the row does not claim the BIOS.
                (RELEASE_PENDING.into(), RowTone::Neutral)
            } else if let Some(profile) = profile.filter(|_| taken && live().is_some_and(|c| c.held() && c.identify_seconds() == 0)) {
                // A hold has the header: a measurement, or another program's request.
                (format!("{profile} \u{b7} held"), RowTone::Neutral)
            } else { fan_chip(profile, taken, taken && lost, temp) };
            let duty = if taken {
                live().map(|c| c.applied_duty).filter(|v| v.is_finite()).map_or(Duty::None, Duty::Engine)
            } else if sampled && live().is_some_and(|c| c.manual == 0) {
                // The BIOS's own PWM register, while an engine that reads the hardware is up.
                live().map(|c| Duty::Bios(f32::from(c.pwm_raw) * 100.0 / 255.0)).unwrap_or(Duty::None)
            } else {
                Duty::None
            };
            let speed = if sampled { fan_speed(header, channel, live().filter(|c| c.rpm_valid == 1).map(|c| c.rpm)) } else { Speed::None };
            FanRow {
                name: channel.map_or_else(|| spare_name(i), |c| c.name.clone()),
                header: header.name.to_owned(),
                profile: profile.map(str::to_string),
                chip,
                tone,
                duty,
                speed,
                failsafe: taken && lost,
                // A header waiting to be released has no profile left to open.
                clickable: taken && profile.is_some(),
            }
        })
        .collect()
}

/// The rows of a stopped engine by its readable hand-back record: a header the record lists may
/// still be under manual control ("Unconfirmed"); every other one was confirmed back on BIOS
/// control. No engine reads the hardware, so duty and speed stay empty.
pub fn mark_recorded(rows: &mut [FanRow], mask: u32) {
    for (index, row) in rows.iter_mut().enumerate() {
        let (chip, tone) = if mask & (1 << index) != 0 {
            ("Unconfirmed", RowTone::Warn)
        } else {
            ("BIOS control", RowTone::Outline)
        };
        row.chip = chip.into();
        row.tone = tone;
    }
}

/// "6 of 8 on mdfan control", or "all 8 on BIOS control".
pub fn fan_summary(rows: &[FanRow]) -> String {
    let driven = rows.iter().filter(|r| matches!(r.duty, Duty::Engine(_))).count();
    if driven == 0 && rows.iter().any(|row| !matches!(row.duty, Duty::Bios(_))) {
        "Header ownership unconfirmed".into()
    } else if driven == 0 {
        format!("all {} on BIOS control", rows.len())
    } else {
        format!("{driven} of {} on mdfan control", rows.len())
    }
}

/// What the Overview's banner offers.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BannerAction {
    /// Run the engine's scheduled task.
    StartEngine,
    /// Post the engine the resume message.
    Resume,
    /// Open Curves on this profile.
    ShowProfile(usize),
    /// Open Fans at the first affected header.
    ShowStalled(usize),
}

/// The id the InfoBar reports a hit on its one action with.
pub const BANNER_ACTION: u32 = 0;

impl BannerAction {
    pub fn kind(&self) -> ActionKind {
        match self {
            BannerAction::StartEngine | BannerAction::Resume => ActionKind::Accent,
            BannerAction::ShowProfile(_) | BannerAction::ShowStalled(_) => ActionKind::Secondary,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Action {
    pub what: BannerAction,
    pub label: String,
}

/// The bar over the Overview that says what is wrong and what to do.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Banner {
    pub severity: Severity,
    pub title: String,
    pub message: String,
    pub action: Option<Action>,
}

/// `names` as a person lists them: "Rear", "Rear and Top", "Rear, Front, and Top".
pub fn join_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} and {b}"),
        _ => format!("{}, and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]),
    }
}

/// Everything the Overview is built from, besides the histories.
#[derive(Clone, Copy, Debug)]
pub struct Live<'a> {
    /// The config the engine runs (the one last applied).
    pub config: &'a Config,
    pub headers: &'a [Header],
    pub status: Option<&'a StatusBlock>,
    pub view: &'a EngineView,
    /// The last good reading of each hardware source.
    pub watch: &'a [Watch; 2],
    /// The wall clock now, in ms.
    pub now_ms: u64,
    /// Why the last "Start the engine" failed.
    pub start_error: Option<&'a str>,
    /// "Start the engine" is under way.
    pub starting: bool,
    /// A pause was posted and the engine has not answered yet.
    pub pausing: bool,
    /// A resume was posted and the engine has not answered yet.
    pub resuming: bool,
    /// A saved configuration is known and the engine's status does not acknowledge it yet, so
    /// `config` may not be what the engine runs.
    pub unconfirmed: bool,
    /// The engine's durable hand-back record (`PendingHeaders`): a mask of header indices that
    /// may still be under manual control, 0 when every header is confirmed on BIOS control, or
    /// why it could not be read. Read only while the engine is off.
    pub hand_back: Option<Result<u32, &'a str>>,
}

/// The Overview's message for a stopped engine that left none: every header is confirmed on
/// BIOS control.
pub const OFF_ON_BIOS: &str = "The fans are on the motherboard's own control.";

/// The Overview's message for a stopped engine that left none, when the hand-back record could
/// not be read.
pub const OFF_UNCONFIRMED: &str =
    "Header ownership is unconfirmed. After a forced stop, check the headers with the recovery tool.";

/// The headers a nonzero hand-back record names, by their board names ("header 9" past the
/// board's last), and what to do about them. The engine hands every recorded header back and
/// confirms BIOS control on its first tick, before it controls anything.
pub fn recorded_message(headers: &[Header], mask: u32) -> String {
    let names: Vec<String> = (0..32)
        .filter(|index| mask & (1 << index) != 0)
        .map(|index| headers.get(index).map_or_else(|| format!("header {index}"), |header| header.name.to_string()))
        .collect();
    let them = if names.len() == 1 { "it" } else { "them" };
    format!(
        "{} may still be under manual control. Start the engine to hand {them} back, or run `fanctl-poc release all` as administrator.",
        join_names(&names.iter().map(String::as_str).collect::<Vec<_>>())
    )
}

/// The banner the Overview shows, if any. The engine's own troubles come first; a lost sensor
/// comes before a refused config, because its fans are on the failsafe now.
pub fn banner(live: &Live, missing: &[BuiltIn]) -> Option<Banner> {
    let config = live.config;
    let stopped = stopped_message(live.status);
    // With no word from the engine, the durable hand-back record says where the headers are.
    let calm = stopped.is_none() && live.hand_back == Some(Ok(0));
    let off = |severity, title: String, message: String| Banner {
        severity,
        title,
        message,
        action: Some(Action { what: BannerAction::StartEngine, label: "Start the engine".into() }),
    };
    Some(match live.view {
        EngineView::Off if live.starting => off(
            Severity::Warning,
            "Starting the engine\u{2026}".into(),
            stopped.unwrap_or_else(|| if calm { OFF_ON_BIOS } else { OFF_UNCONFIRMED }.into()),
        ),
        EngineView::Off if live.start_error.is_some() => off(
            Severity::Error,
            "The engine could not be started".into(),
            live.start_error.unwrap_or_default().into(),
        ),
        EngineView::Off => off(
            if calm { Severity::Info } else { Severity::Warning },
            "The engine is not running".into(),
            match (stopped, live.hand_back) {
                (Some(message), _) => message,
                (None, Some(Ok(0))) => OFF_ON_BIOS.into(),
                (None, Some(Ok(mask))) => recorded_message(live.headers, mask),
                (None, _) => OFF_UNCONFIRMED.into(),
            },
        ),
        EngineView::Failed(message) => Banner {
            severity: Severity::Error,
            title: if message.starts_with("Configuration unavailable.") {
                "The configuration could not be loaded"
            } else if message.starts_with("Recovery needed:") {
                "Header recovery needed"
            } else {
                "The engine could not read the hardware"
            }.into(),
            message: if message.is_empty() {
                "Nothing is controlled; the fans are on the motherboard's automatic control.".into()
            } else {
                message.clone()
            },
            action: None,
        },
        EngineView::Paused(message) => Banner {
            severity: Severity::Warning,
            title: "Control is paused".into(),
            message: if message.is_empty() {
                "Every fan is on the motherboard's automatic control until you resume.".into()
            } else {
                message.clone()
            },
            // While the resume is under way the button stays, disabled, so the bar keeps its
            // height; the window disables it from `Live::resuming`.
            action: Some(Action { what: BannerAction::Resume, label: "Resume".into() }),
        },
        EngineView::Running if live.status.is_some_and(|block| !block.message().is_empty()) => Banner {
            severity: Severity::Error, title: "Engine reported a problem".into(),
            message: live.status.unwrap().message().into(), action: None,
        },
        _ if !missing.is_empty() => return Some(lost_banner(config, missing, live.watch, live.now_ms)),
        EngineView::ConfigError(message) => Banner {
            severity: Severity::Error,
            title: "The config file has an error".into(),
            message: format!(
                "{} The engine keeps its last good config until the file is fixed.",
                message.trim_end_matches('.')
            ),
            action: None,
        },
        EngineView::Starting => Banner {
            severity: Severity::Info,
            title: "The engine is starting".into(),
            // The engine says why it is still starting (for example headers recorded by an
            // earlier process that cannot be checked yet); the generic text only when it is silent.
            message: live
                .status
                .map(|block| block.message().trim())
                .filter(|message| !message.is_empty())
                .map_or_else(|| "Waiting for the first control tick.".into(), str::to_string),
            action: None,
        },
        EngineView::Running => return None,
    })
}

/// The banner for a hardware reading that stopped reporting.
fn lost_banner(config: &Config, missing: &[BuiltIn], watch: &[Watch; 2], now_ms: u64) -> Banner {
    let names = join_names(&missing.iter().map(|b| b.label()).collect::<Vec<_>>());
    let ago = missing.iter().filter_map(|b| watch[b.at()].ago_ms(now_ms)).min();
    let title = match ago {
        Some(ms) => format!("{names} stopped reporting {} ago", ago_text(ms)),
        None => format!("{names} is not reporting"),
    };
    let action = profiles_in_use(config)
        .into_iter()
        .find(|&k| profile_lost(config, k, missing).is_some())
        .map(|k| Action {
            what: BannerAction::ShowProfile(k),
            label: format!("Show the {} profile", config.profiles[k].name),
        });
    Banner {
        severity: Severity::Warning,
        title,
        message: "Affected profiles hold the last reading for up to 3 seconds, then request full duty. See the applied duty and RPM below.".into(),
        action,
    }
}

/// Everything the Overview draws.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Overview {
    pub badge: Option<Badge>,
    pub banner: Option<Banner>,
    pub tiles: Vec<Tile>,
    pub rows: Vec<FanRow>,
    pub summary: String,
    /// "polling every 1 s"; empty when the engine is not publishing.
    pub poll: String,
    /// The header offers "Pause control".
    pub pause: bool,
    pub pausing: bool,
    /// A resume was posted and the engine has not answered yet.
    pub resuming: bool,
    /// The rows show a saved configuration that the live engine has not acknowledged yet.
    pub pending: bool,
}

/// The Overview's model: the header's chip and banner, one tile per temperature, and one row per
/// fan header. Each tile is given its history's slot (made on first use), and the histories of
/// names no longer shown are let go.
pub fn overview(live: &Live, hist: &mut Histories) -> Overview {
    let (config, status, view) = (live.config, live.status, live.view);
    let mut missing = missing_builtins(view, status);
    let used = profiles_in_use(config);
    missing.retain(|source| used.iter().any(|&k| profile_lost(config, k, &[*source]).is_some())
        && live.watch[source.at()].ago_ms(live.now_ms).is_none_or(|age| age > 3000));
    let alive = view.alive();
    let no_reading = match view {
        EngineView::Starting => "waiting for the first reading",
        EngineView::Off | EngineView::Failed(_) => "waiting for the engine",
        _ => "no reading",
    };
    let mut tiles: Vec<Tile> = BuiltIn::BOTH
        .into_iter()
        .map(|b| {
            let value = status.map(|s| b.value(s)).filter(|v| v.is_finite());
            // Only an input an assigned profile reads, missing past the grace the banner gives
            // it, is counted as 100 \u{b0}C; an unused or briefly missing one just has no reading.
            let lost = missing.contains(&b);
            let slot = hist.slot(b.source());
            Tile {
                label: b.label().to_string(),
                kind: String::new(),
                value,
                lost: lost.then(|| Loss { last: live.watch[b.at()].last, ago_ms: live.watch[b.at()].ago_ms(live.now_ms) }),
                hint: if value.is_none() && !lost { no_reading.to_string() } else { String::new() },
                failsafe: None,
                slot,
                samples: hist.get(slot).map_or(0, History::len),
            }
        })
        .collect();
    // The derived sensors as the engine reports them; with no engine, as the config has them.
    let named: Vec<(String, Option<f32>, Option<usize>)> = match status.filter(|_| alive) {
        Some(block) => block
            .sensors()
            .map(|(name, value)| {
                (name.to_string(), value.is_finite().then_some(value), config.sensors.iter().position(|s| s.name == name))
            })
            .collect(),
        None => config
            .sensors
            .iter()
            .enumerate()
            .map(|(i, sensor)| (sensor.name.clone(), None, Some(i)))
            .collect(),
    };
    for (name, value, index) in named {
        let failsafe = missing
            .iter()
            .copied()
            .find(|&lost| index.is_some_and(|i| sensor_reads(config, i, lost.source())));
        let slot = hist.slot(&name);
        tiles.push(Tile {
            label: name,
            kind: index.map_or_else(String::new, |i| sensor_kind_text(&config.sensors[i].kind)),
            value,
            lost: None,
            hint: if alive && value.is_none() { no_reading.to_string() } else { String::new() },
            failsafe,
            slot,
            samples: hist.get(slot).map_or(0, History::len),
        });
    }
    let keys: Vec<&str> = tiles
        .iter()
        .enumerate()
        .map(|(i, tile)| BuiltIn::BOTH.get(i).map_or(tile.label.as_str(), |b| b.source()))
        .collect();
    hist.retain(&keys);
    let mut rows = fan_rows(config, status, view, &missing, live.headers);
    // A stopped engine's hand-back record says which headers it may have left manual.
    let recorded = match (view, live.hand_back) {
        (EngineView::Off, Some(Ok(mask))) => Some(mask),
        _ => None,
    };
    if let Some(mask) = recorded {
        mark_recorded(&mut rows, mask);
    }
    let banner = stall_banner(live, &rows).or_else(|| banner(live, &missing));
    let fault = matches!(view, EngineView::Running) && banner.as_ref().is_some_and(|b| b.severity == Severity::Error);
    Overview {
        badge: if fault { Some(Badge { label: "Check engine".into(), tone: StatusTone::Error }) } else { badge(view, &missing) },
        banner,
        summary: if rows.is_empty() { String::new() } else if recorded.is_some() {
            if rows.iter().any(|r| r.chip == "Unconfirmed") {
                "Check header ownership".into()
            } else {
                format!("all {} on BIOS control", rows.len())
            }
        } else if !view.reading() {
            "Header ownership unconfirmed".into()
        } else if rows.iter().any(|r| r.chip == "Manual" || r.chip == "Unconfirmed") {
            "Check header ownership".into()
        } else { fan_summary(&rows) },
        poll: if alive { poll_text(config.poll_interval_ms) } else { String::new() },
        pause: view.can_pause(),
        pausing: live.pausing && view.can_pause(),
        resuming: live.resuming && view.can_resume(),
        // A refused configuration has its own banner; a stopped or failed engine runs nothing.
        pending: live.unconfirmed && matches!(view, EngineView::Running | EngineView::Paused(_) | EngineView::Starting),
        rows,
        tiles,
    }
}

fn stall_banner(live: &Live, rows: &[FanRow]) -> Option<Banner> {
    let status = live.status.filter(|_| live.view.controlling())?;
    let mut first = None;
    let mut pump = false;
    let mut names = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if status.channels[index].stalled == 1 {
            first.get_or_insert(index);
            pump |= live.headers[index].configured(channel_of(live.config, index)).role == HeaderRole::Pump;
            names.push(row.name.as_str());
        }
    }
    let first = first?;
    Some(Banner {
        severity: Severity::Error,
        title: if pump { "The pump has stopped" } else { "Fan stall detected" }.into(),
        message: format!("Stalled: {}", join_names(&names)),
        action: Some(Action { what: BannerAction::ShowStalled(first), label: "Show on the Fans page".into() }),
    })
}

// ---- what the sensors page says ---------------------------------------------------------------

/// How a derived sensor's kind is written: "Time average \u{b7} 20 s", "Mix \u{b7} maximum".
pub fn sensor_kind_text(kind: &SensorKind) -> String {
    match kind {
        SensorKind::Offset { degrees, proportional, .. } => format!("Offset · {degrees:+} {}", if *proportional { "%" } else { "°C" }),
        SensorKind::File { slot } => format!("File · slot {slot}"),
        SensorKind::BoardTemperature { input } => format!("IT8689E · T{input}"),
        SensorKind::TimeAverage { time_window_seconds, .. } => {
            format!("Time average \u{b7} {time_window_seconds} s")
        }
        SensorKind::ExponentialMovingAvg { time_window_seconds, .. } => {
            format!("EMA \u{b7} {time_window_seconds} s")
        }
        SensorKind::Mix { mix_function, .. } => {
            format!("Mix \u{b7} {}", mix_function_text(*mix_function))
        }
    }
}

/// "minimum", "maximum", "delta", "average" or "sum".
pub fn mix_function_text(f: MixFunction) -> &'static str {
    match f {
        MixFunction::Min => "minimum",
        MixFunction::Max => "maximum",
        MixFunction::Delta => "delta",
        MixFunction::Avg => "average",
        MixFunction::Sum => "sum",
        MixFunction::Subtract => "subtract",
    }
}

/// Create a standalone curve. Copies include the entire response, never its assignments.
pub fn add_curve(config: &mut Config, source: Option<usize>) -> Option<usize> {
    use fanctl_core::config::{MAX_NAME_LEN, Profile, SOURCE_CPU_PACKAGE};
    if config.profiles.len() >= 128 { return None; }
    let mut profile = match source {
        Some(index) => config.profiles.get(index)?.clone(),
        None => Profile {
            curve: Default::default(),
            name: "Curve".into(),
            sensor: SOURCE_CPU_PACKAGE.into(),
            speed_profile: vec![(20.0, 30), (50.0, 30), (65.0, 40), (75.0, 55), (85.0, 80), (92.0, 100)],
            function: Default::default(),
        },
    };
    for n in 1.. {
        let suffix = match (source, n) {
            (Some(_), 1) => " copy".into(),
            (Some(_), _) => format!(" copy {n}"),
            _ => format!(" {n}"),
        };
        let end = profile.name.floor_char_boundary(MAX_NAME_LEN - suffix.len());
        let name = format!("{}{suffix}", &profile.name[..end]);
        if !config.profiles.iter().any(|p| p.name == name)
            && config.nvidia_profile.as_ref() != Some(&name)
            && !config.channels.iter().any(|c| c.profile.as_ref() == Some(&name)) {
            profile.name = name;
            break;
        }
    }
    config.profiles.push(profile);
    Some(config.profiles.len() - 1)
}

pub fn sensor_users(config: &Config, index: usize) -> Vec<String> {
    let name = config.sensors[index].name.as_str();
    config.profiles.iter().filter(|p| p.sensor == name).map(|p| format!("curve {}", p.name))
        .chain(config.sensors.iter().enumerate()
            .filter(|(i, s)| *i != index && s.kind.sources().contains(&name))
            .map(|(_, s)| format!("sensor {}", s.name)))
        .collect()
}

pub fn curve_users(config: &Config, name: &str) -> Vec<String> {
    let mut users = fans_of(config, name);
    users.extend(config.profiles.iter().filter(|p| p.curve.inputs().any(|n| n == name))
        .map(|p| format!("curve {}", p.name)));
    users
}

/// The fans a profile drives, in header order.
pub fn fans_of(config: &Config, profile: &str) -> Vec<String> {
    (0..CHANNEL_COUNT)
        .filter_map(|i| channel_of(config, i))
        .filter(|c| config.profile_for(c).map(String::as_str) == Some(profile))
        .map(|c| c.name.clone())
        .chain((config.nvidia_profile.as_deref() == Some(profile)).then(|| "NVIDIA GPU 0".into()))
        .collect()
}

/// What the sensor at `index` is for: which profiles read it, which fans they run, and what its
/// kind does. `None` past the last sensor.
pub fn sensor_note(config: &Config, index: usize) -> Option<String> {
    let sensor = config.sensors.get(index)?;
    let profiles: Vec<&str> = config
        .profiles
        .iter()
        .filter(|p| p.sensor == sensor.name)
        .map(|p| p.name.as_str())
        .collect();
    let fans: Vec<String> = profiles.iter().flat_map(|p| fans_of(config, p)).collect();
    let fans: Vec<&str> = fans.iter().map(String::as_str).collect();
    let mut text = match profiles.as_slice() {
        [] => format!("{} drives no profile yet.", sensor.name),
        [one] => format!("{} drives the {} profile", sensor.name, one),
        _ => format!("{} drives the {} profiles", sensor.name, join_names(&profiles)),
    };
    if !profiles.is_empty() {
        if fans.is_empty() {
            text.push('.');
        } else {
            let verb = if profiles.len() == 1 { "runs" } else { "run" };
            text.push_str(&format!(", which {verb} {}.", join_names(&fans)));
        }
    }
    let derived: Vec<_> = config.sensors.iter().filter(|s| s.kind.sources().contains(&sensor.name.as_str()))
        .map(|s| s.name.as_str()).collect();
    if !derived.is_empty() {
        text.push_str(&format!(" Input to {}.", join_names(&derived)));
    }
    text.push(' ');
    if let SensorKind::File { slot } = sensor.kind {
        text.push_str(&format!(r"Read °C from %APPDATA%\mdfan\sensors\{slot}.sensor or {slot}.txt (one only). Refresh within 5 seconds; a missing or invalid reading triggers full duty."));
        return Some(text);
    }
    text.push_str(match &sensor.kind {
        SensorKind::File { .. } => unreachable!(),
        SensorKind::Offset { .. } => "Adds a signed temperature correction. Missing and critical inputs stay protected.",
        SensorKind::BoardTemperature { .. } => "Direct motherboard reading in °C. The input number identifies the chip channel.",
        SensorKind::TimeAverage { .. } => {
            "A time average trails its input, so the fans stay quiet through short spikes."
        }
        SensorKind::ExponentialMovingAvg { .. } => {
            "An exponential average follows its input a little more closely than a time average does, smoothing short spikes."
        }
        SensorKind::Mix { mix_function, .. } => match mix_function {
            MixFunction::Min => "It follows the coolest of its inputs.",
            MixFunction::Max => "It follows the warmest of its inputs.",
            MixFunction::Avg => "It sits between its inputs.",
            MixFunction::Delta => "It is the spread between its warmest and its coolest input.",
            MixFunction::Sum => "It is the sum of its inputs.",
            MixFunction::Subtract => "Subtracts the remaining inputs from the first, down to zero.",
        },
    });
    Some(text)
}

// ---- what the fans page says ------------------------------------------------------------------

/// The widest an Identify button's label gets, so every button keeps one width.
pub fn identify_longest() -> String {
    format!("Identifying \u{b7} {IDENTIFY_SECONDS} s")
}

/// The Identify button's label: the countdown while it runs, an ellipsis while the engine has
/// not answered yet, or "Identify".
pub fn identify_label(seconds_left: u8, pending: bool) -> String {
    if seconds_left > 0 {
        format!("Identifying \u{b7} {seconds_left} s")
    } else if pending {
        "Identifying\u{2026}".into()
    } else {
        "Identify".into()
    }
}

/// The note on the pump's row: the floor the config enforces for it.
pub fn pump_note() -> String {
    format!("never below {PUMP_MIN_DUTY} %")
}

/// The note under the Fans page explains Identify, the pump floor, and the tach setting.
pub fn fans_note() -> String {
    format!(
        "Identify runs one header at full speed for {IDENTIFY_SECONDS} seconds, so you can see which fan it is. A header without a profile stays on BIOS control. The pump never runs below {PUMP_MIN_DUTY} %. Check No tach if the connected fan has no speed signal."
    )
}

// ---- the footer and the rail's badges ---------------------------------------------------------

/// One thing with unsaved changes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PendingEdit {
    pub page: Page,
    /// What is changed, as the footer says it after the count: "to Case".
    pub phrase: String,
    pub changes: u32,
    /// For a profile: how many fans it drives, so Apply can say what it changes.
    pub fans: Option<usize>,
}

/// The difference between the config on disk and the one being edited, counted per subject.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Pending {
    pub edits: Vec<PendingEdit>,
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    pub fn total(&self) -> u32 {
        self.edits.iter().map(|e| e.changes).sum()
    }

    /// The count the rail puts on a page; `None` when the page has nothing pending.
    pub fn count_on(&self, page: Page) -> Option<u32> {
        let count: u32 = self.edits.iter().filter(|e| e.page == page).map(|e| e.changes).sum();
        (count > 0).then_some(count)
    }

    /// What the footer says is pending, or `None` when nothing is. `on` is the page shown, so
    /// edits made elsewhere say where they are.
    pub fn footer(&self, on: Page) -> Option<String> {
        let first = self.edits.first()?;
        let pages: Vec<(Page, u32)> = Page::ALL
            .iter()
            .filter_map(|p| self.count_on(*p).map(|count| (*p, count)))
            .collect();
        if self.edits.len() > 1 {
            let parts: Vec<String> =
                pages.iter().map(|(page, count)| format!("{count} on {}", page.label())).collect();
            return Some(format!("{} \u{b7} {}", changes_text(self.total()), parts.join(", ")));
        }
        let mut text = format!("{} {}", changes_text(first.changes), first.phrase);
        if first.page != on {
            text.push_str(&format!(", on {}", first.page.label()));
        }
        match first.fans {
            Some(1) => text.push_str(" \u{b7} Apply changes its fan"),
            Some(count) => text.push_str(&format!(" \u{b7} Apply changes all {count} of its fans")),
            None => {}
        }
        Some(text)
    }
}

fn changes_text(count: u32) -> String {
    if count == 1 {
        "1 unsaved change".to_string()
    } else {
        format!("{count} unsaved changes")
    }
}

/// How many settings of a profile's function differ.
fn function_changes(a: &Function, b: &Function) -> u32 {
    let mut count = u32::from(a.step_size_min != b.step_size_min)
        + u32::from(a.step_size_max != b.step_size_max)
        + u32::from(a.step_size_min_decreasing != b.step_size_min_decreasing)
        + u32::from(a.step_size_max_decreasing != b.step_size_max_decreasing)
        + u32::from(a.threshold_hopping != b.threshold_hopping)
        + u32::from(a.bypass_min_at_extremes != b.bypass_min_at_extremes);
    count += match (&a.kind, &b.kind) {
        (FunctionKind::Identity, FunctionKind::Identity) => 0,
        (
            FunctionKind::Standard {
                deviance: a_deviance,
                only_downward: a_only_down,
                response_delay: a_delay,
                deviance_decreasing: a_deviance_down,
                response_delay_decreasing: a_delay_down,
                ignore_hysteresis_at_limits: a_limits,
            },
            FunctionKind::Standard {
                deviance: b_deviance,
                only_downward: b_only_down,
                response_delay: b_delay,
                deviance_decreasing: b_deviance_down,
                response_delay_decreasing: b_delay_down,
                ignore_hysteresis_at_limits: b_limits,
            },
        ) => {
            u32::from(a_deviance != b_deviance)
                + u32::from(a_only_down != b_only_down)
                + u32::from(a_delay != b_delay)
                + u32::from(a_deviance_down != b_deviance_down)
                + u32::from(a_delay_down != b_delay_down)
                + u32::from(a_limits != b_limits)
        }
        _ => 1,
    };
    count
}

/// How many settings of a sensor differ (its name, its input, its window, its function, its
/// sources; a change of kind is one).
fn sensor_changes(a: &CustomSensor, b: &CustomSensor) -> u32 {
    let mut count = u32::from(a.name != b.name);
    count += match (&a.kind, &b.kind) {
        (SensorKind::BoardTemperature { input: a }, SensorKind::BoardTemperature { input: b }) => u32::from(a != b),
        (
            SensorKind::TimeAverage { source: a_source, time_window_seconds: a_window },
            SensorKind::TimeAverage { source: b_source, time_window_seconds: b_window },
        )
        | (
            SensorKind::ExponentialMovingAvg { source: a_source, time_window_seconds: a_window },
            SensorKind::ExponentialMovingAvg { source: b_source, time_window_seconds: b_window },
        ) => u32::from(a_source != b_source) + u32::from(a_window != b_window),
        (
            SensorKind::Mix { mix_function: a_function, sources: a_sources },
            SensorKind::Mix { mix_function: b_function, sources: b_sources },
        ) => u32::from(a_function != b_function) + u32::from(a_sources != b_sources),
        _ => u32::from(a.kind != b.kind),
    };
    count
}

/// The difference between the saved config and the edited one, by subject: each changed
/// profile, sensor and fan header is one entry with the number of its settings that differ. A
/// difference none of those sees (a field the window does not edit) still counts once, so what
/// is pending is never shown as nothing.
pub fn pending(saved: &Config, edit: &Config) -> Pending {
    let mut edits = Vec::new();
    if saved.nvidia_profile != edit.nvidia_profile {
        edits.push(PendingEdit {
            page: Page::Curves,
            phrase: "to NVIDIA GPU 0 fan control".into(),
            changes: 1,
            fans: None,
        });
    }
    for b in &edit.profiles {
        let Some(a) = saved.profiles.iter().find(|p| p.name == b.name) else { continue };
        let count = u32::from(a.curve != b.curve) + u32::from(a.sensor != b.sensor)
            + u32::from(a.speed_profile != b.speed_profile)
            + function_changes(&a.function, &b.function);
        if count > 0 {
            edits.push(PendingEdit {
                page: Page::Curves,
                phrase: format!("to {}", b.name),
                changes: count,
                fans: Some(fans_of(edit, &b.name).len()),
            });
        }
    }
    if saved.fan_layout != edit.fan_layout {
        edits.push(PendingEdit { page: Page::Fans, phrase: "to fan order and groups".into(), changes: 1, fans: None });
    }
    for added in edit.profiles.iter().filter(|b| !saved.profiles.iter().any(|a| a.name == b.name)) {
        edits.push(PendingEdit {
            page: Page::Curves,
            phrase: format!("(the new profile {})", added.name),
            changes: 1,
            fans: None,
        });
    }
    for removed in saved.profiles.iter().filter(|a| !edit.profiles.iter().any(|b| b.name == a.name)) {
        edits.push(PendingEdit {
            page: Page::Curves,
            phrase: format!("(profile {} removed)", removed.name),
            changes: 1,
            fans: None,
        });
    }
    // The sensors match by name: a removal in the middle must not turn the ones after it into
    // phantom edits. A rename is a removal and an addition of its new name.
    if saved.tray_sensors != edit.tray_sensors {
        edits.push(PendingEdit { page: Page::Sensors, phrase: "to tray icons".into(), changes: 1, fans: None });
    }
    for b in &edit.sensors {
        let Some(a) = saved.sensors.iter().find(|s| s.name == b.name) else { continue };
        let count = sensor_changes(a, b);
        if count > 0 {
            edits.push(PendingEdit { page: Page::Sensors, phrase: format!("to {}", b.name), changes: count, fans: None });
        }
    }
    for added in &edit.sensors {
        if !saved.sensors.iter().any(|s| s.name == added.name) {
            edits.push(PendingEdit {
                page: Page::Sensors,
                phrase: format!("(the new sensor {})", added.name),
                changes: 1,
                fans: None,
            });
        }
    }
    for removed in &saved.sensors {
        if !edit.sensors.iter().any(|s| s.name == removed.name) {
            edits.push(PendingEdit {
                page: Page::Sensors,
                phrase: format!("(sensor {} removed)", removed.name),
                changes: 1,
                fans: None,
            });
        }
    }
    for index in 0..CHANNEL_COUNT {
        let cell = |config: &Config| {
            channel_of(config, index).map_or(
                (spare_name(index), None, 0, true, false),
                |c| (c.name.clone(), config.profile_for(c).cloned(), c.min_duty, c.tach, c.case_fan),
            )
        };
        let (saved_name, saved_profile, saved_min, saved_tach, saved_case) = cell(saved);
        let (edit_name, edit_profile, edit_min, edit_tach, edit_case) = cell(edit);
        let start_stop = |cfg: &Config| channel_of(cfg, index)
            .map_or((0, 0, 0), |c| (c.start_duty, c.start_duration_ms, c.stop_duty));
        let (start, duration, stop) = start_stop(saved);
        let (new_start, new_duration, new_stop) = start_stop(edit);
        let count = u32::from(saved_name != edit_name)
            + u32::from(start != new_start)
            + u32::from(duration != new_duration)
            + u32::from(stop != new_stop)
            + u32::from(saved_profile != edit_profile)
            + u32::from(saved_min != edit_min)
            + u32::from(saved_tach != edit_tach)
            + u32::from(saved_case != edit_case);
        if count > 0 {
            let name = if edit_name.is_empty() { spare_name(index) } else { edit_name };
            edits.push(PendingEdit { page: Page::Fans, phrase: format!("to {name}"), changes: count, fans: None });
        }
    }
    if edits.is_empty() && saved != edit {
        edits.push(PendingEdit { page: Page::Curves, phrase: "to the config".into(), changes: 1, fans: None });
    }
    Pending { edits }
}

/// Whether the engine's published `config_revision` acknowledges the saved configuration `name`
/// whose settings fingerprint is `revision` (zero: unknown, never acknowledged). The engine
/// publishes [`named_revision`], so switching to another name with identical settings counts only
/// once the engine has loaded that name. An engine from before the name was published reports
/// the settings fingerprint alone; that is still accepted, as it was then.
pub fn engine_accepted(published: u32, revision: u32, name: &str) -> bool {
    revision != 0 && (published == named_revision(revision, name) || published == revision)
}

/// The footer's one quiet line when nothing is pending. A config file that does not exist yet
/// is said so: the engine is using its built-in default, not this config. "Applied" needs
/// `accepted`, the engine's acknowledgement of the saved configuration ([`engine_accepted`]);
/// an engine that is not running or controls nothing cannot give one.
pub fn footer_quiet(view: &EngineView, fresh: bool, accepted: bool) -> &'static str {
    match view {
        _ if fresh => "No config file yet \u{b7} these are the built-in defaults \u{b7} Apply saves them",
        EngineView::ConfigError(_) => "Saved on disk \u{b7} the engine refused a configuration",
        EngineView::Off => "Saved on disk \u{b7} the engine is not running",
        EngineView::Failed(_) => "Saved on disk \u{b7} the engine is not controlling the fans",
        _ if !accepted => "Saved on disk \u{b7} waiting for engine confirmation",
        EngineView::Paused(_) => "All changes applied \u{b7} the engine is paused",
        EngineView::Starting => "All changes applied \u{b7} the engine is starting",
        EngineView::Running => "All changes applied \u{b7} the engine is using this config",
    }
}

/// The fan-header card's caption: the rows shown when not all fit (`shown`, 1-based, end
/// inclusive), and a pending mark while the engine has not acknowledged the saved configuration
/// whose names and profiles the rows show.
pub fn fan_card_caption(shown: Option<(usize, usize)>, pending: bool) -> String {
    let mut caption = match shown {
        Some((first, last)) => format!("FAN HEADERS {first}\u{2013}{last}"),
        None => "FAN HEADERS".into(),
    };
    if pending {
        caption.push_str(SAVED_PENDING);
    }
    caption
}

/// What the fan-header caption adds while the saved configuration is not yet the engine's.
pub const SAVED_PENDING: &str = " \u{b7} SAVED CONFIG PENDING";

// ---- the response settings --------------------------------------------------------------------

/// What the engine takes for a hysteresis band or a response delay the config leaves out.
pub const DEVIANCE_DEFAULT: f32 = 2.0;
pub const DELAY_DEFAULT: u8 = 3;

/// The numbers the two response sentences show, as the engine reads them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Response {
    pub deviance_up: f32,
    pub delay_up: u8,
    pub step_up: u8,
    pub deviance_down: f32,
    pub delay_down: u8,
    pub step_down: u8,
    /// The smallest change the engine bothers to make, going up.
    pub skip_up: u8,
    /// The same going down, when it differs from the one going up.
    pub skip_down: Option<u8>,
    /// Fan Control's "Ignore hysteresis at limits": at the curve's ends the hysteresis band
    /// no longer holds the duty (the response delay still does).
    pub at_limits: bool,
}

/// The engine's own step sizes: (least up, most up, least down, most down). A least-down of 0
/// means the down sizes are the up ones; a most of 0 is a fixed step of the least.
pub fn step_sizes(f: &Function) -> (u8, u8, u8, u8) {
    let symmetric = f.step_size_min_decreasing == 0;
    let up_min = f.step_size_min;
    let up_max = if f.step_size_max == 0 { up_min } else { f.step_size_max };
    let down_min = if symmetric { up_min } else { f.step_size_min_decreasing };
    let down_max = if symmetric {
        up_max
    } else if f.step_size_max_decreasing == 0 {
        down_min
    } else {
        f.step_size_max_decreasing
    };
    (up_min, up_max, down_min, down_max)
}

/// The response numbers of a Standard function; `None` for an Identity one, which has none.
/// A down value the config leaves out is the up one, as the engine reads it.
pub fn response(f: &Function) -> Option<Response> {
    let FunctionKind::Standard {
        deviance,
        response_delay,
        deviance_decreasing,
        response_delay_decreasing,
        ignore_hysteresis_at_limits,
        ..
    } = &f.kind
    else {
        return None;
    };
    let deviance_up = deviance.unwrap_or(DEVIANCE_DEFAULT);
    let delay_up = response_delay.unwrap_or(DELAY_DEFAULT);
    let (up_min, up_max, down_min, down_max) = step_sizes(f);
    Some(Response {
        deviance_up,
        delay_up,
        step_up: up_max,
        deviance_down: deviance_decreasing.unwrap_or(deviance_up),
        delay_down: response_delay_decreasing.unwrap_or(delay_up),
        step_down: down_max,
        skip_up: up_min,
        skip_down: (down_min != up_min).then_some(down_min),
        at_limits: ignore_hysteresis_at_limits.unwrap_or(false),
    })
}

/// The eight number fields of the response, in the order deviance up, delay up, step up,
/// deviance down, delay down, step down, skip up, skip down: the least and the greatest each
/// takes, its value, and its decimals. A step is never smaller than the smallest change it is
/// gated by, and the smallest change never larger than a step, so the two always agree.
pub fn response_fields(r: &Response) -> [(f64, f64, f64, u8); 8] {
    let skip_down = f64::from(r.skip_down.unwrap_or(r.skip_up));
    let step_down = f64::from(r.step_down);
    [
        (0.0, 20.0, f64::from(r.deviance_up), 1),
        (0.0, 60.0, f64::from(r.delay_up), 0),
        (f64::from(r.skip_up), 100.0, f64::from(r.step_up), 0),
        (0.0, 20.0, f64::from(r.deviance_down), 1),
        (0.0, 60.0, f64::from(r.delay_down), 0),
        (skip_down, 100.0, step_down, 0),
        (1.0, f64::from(r.step_up).min(step_down), f64::from(r.skip_up), 0),
        (1.0, f64::from(r.step_up).min(step_down), skip_down, 0),
    ]
}

/// Makes the function a complete Standard one, as the engine needs it to act at all: the three
/// fields it requires are filled with the defaults where the config leaves them out.
fn make_standard(f: &mut Function) {
    if matches!(f.kind, FunctionKind::Identity) {
        f.kind = FunctionKind::Standard {
            deviance: Some(DEVIANCE_DEFAULT),
            only_downward: Some(false),
            response_delay: Some(DELAY_DEFAULT),
            deviance_decreasing: None,
            response_delay_decreasing: None,
            ignore_hysteresis_at_limits: None,
        };
    }
    if let FunctionKind::Standard { deviance, only_downward, response_delay, .. } = &mut f.kind {
        let (d, o, r) = (*deviance, *only_downward, *response_delay);
        *deviance = Some(d.unwrap_or(DEVIANCE_DEFAULT));
        *only_downward = Some(o.unwrap_or(false));
        *response_delay = Some(r.unwrap_or(DELAY_DEFAULT));
    }
}

/// Sets the hysteresis band for rising temperatures.
pub fn set_deviance_up(f: &mut Function, value: f32) {
    make_standard(f);
    if let FunctionKind::Standard { deviance, .. } = &mut f.kind {
        *deviance = Some(value);
    }
}

/// Sets how long a rise must hold before the duty follows.
pub fn set_delay_up(f: &mut Function, value: u8) {
    make_standard(f);
    if let FunctionKind::Standard { response_delay, .. } = &mut f.kind {
        *response_delay = Some(value);
    }
}

/// Sets the largest step up.
pub fn set_step_up(f: &mut Function, value: u8) {
    make_standard(f);
    f.step_size_max = value;
}

/// Sets the hysteresis band for falling temperatures: its own value from now on (the config
/// said "the same as rising" by leaving it out).
pub fn set_deviance_down(f: &mut Function, value: f32) {
    make_standard(f);
    if let FunctionKind::Standard { deviance_decreasing, .. } = &mut f.kind {
        *deviance_decreasing = Some(value);
    }
}

/// Sets how long a fall must hold: its own value from now on.
pub fn set_delay_down(f: &mut Function, value: u8) {
    make_standard(f);
    if let FunctionKind::Standard { response_delay_decreasing, .. } = &mut f.kind {
        *response_delay_decreasing = Some(value);
    }
}

/// Sets the largest step down. The down sizes become its own: a least-down of 0 would make the
/// engine take the up sizes and ignore this one, so it gets the least-up it stood for.
pub fn set_step_down(f: &mut Function, value: u8) {
    make_standard(f);
    if f.step_size_min_decreasing == 0 {
        f.step_size_min_decreasing = f.step_size_min.max(1);
    }
    f.step_size_max_decreasing = value;
}

/// Sets the smallest change the engine bothers to make. The down one follows while it stood
/// for the same number; one that was set apart keeps its own value.
pub fn set_skip_up(f: &mut Function, value: u8) {
    make_standard(f);
    let shared = f.step_size_min_decreasing == f.step_size_min;
    f.step_size_min = value.max(1);
    if shared {
        f.step_size_min_decreasing = f.step_size_min;
    }
}

/// Sets the smallest change going down, apart from the one going up.
pub fn set_skip_down(f: &mut Function, value: u8) {
    make_standard(f);
    f.step_size_min_decreasing = value.max(1);
}

/// Sets "skip the wait at the curve's ends".
/// Off is stored as "left out" (`None`), the engine's reading of it, so a config that never
/// used the flag does not grow the key when it is switched off again.
pub fn set_at_limits(f: &mut Function, on: bool) {
    make_standard(f);
    if let FunctionKind::Standard { ignore_hysteresis_at_limits, .. } = &mut f.kind {
        *ignore_hysteresis_at_limits = on.then_some(true);
    }
}

/// The Standard responses the window switched to "Direct", one slot per profile, so switching
/// back restores the values the profile had instead of the defaults. `Default` is empty.
#[derive(Default)]
pub struct ResponseMemory {
    kinds: Vec<Option<Function>>,
}

impl ResponseMemory {
    pub fn remove(&mut self, index: usize) {
        if index < self.kinds.len() { self.kinds.remove(index); }
    }
}

/// Switches the response of the profile `at` between the two kinds: "Smoothed" (a Standard
/// function with hysteresis, a response delay and step limits) or "Direct" (an Identity that
/// follows its curve). Going Direct keeps the Standard fields in `memory`, and going back
/// restores them — a round trip is no longer a reset to the defaults. A profile that had no
/// Standard response still gets the completed default one, as before.
pub fn set_response_kind(f: &mut Function, at: usize, standard: bool, memory: &mut ResponseMemory) {
    if memory.kinds.len() <= at {
        memory.kinds.resize(at + 1, None);
    }
    if standard {
        if let Some(saved) = memory.kinds[at].take() {
            *f = saved;
        } else {
            make_standard(f);
        }
    } else if matches!(f.kind, FunctionKind::Standard { .. }) {
        memory.kinds[at] = Some(std::mem::replace(f, Function { step_size_min: 1, ..Function::default() }));
    }
}

// ---- the curve editor's geometry --------------------------------------------------------------

/// The range the plain editors clamp a point to: 20..110 \u{b0}C. The window's own graph uses
/// [`temp_axis`], which ends at 100 \u{b0}C, with the `_in` forms of these functions.
pub const TEMP_MIN: f32 = 20.0;
#[cfg(test)]
pub const TEMP_MAX: f32 = 110.0;

/// The range the window's temperature field and its point drags clamp a point to: the field's
/// own 0..150 \u{b0}C, wider than the graph's default axis, so a point typed outside what the
/// axis shows widens the axis ([`temp_axis`]) instead of being pulled into it.
pub const TEMP_FIELD_MIN: f32 = 0.0;
pub const TEMP_FIELD_MAX: f32 = 150.0;

/// Where the graph's temperature axis ends while every point is inside it.
pub const TEMP_DEFAULT_MAX: f32 = 100.0;

/// The graph's temperature axis: 20..100 \u{b0}C unless a point lies outside, then widened to
/// the next multiple of 20 (or lowered to the previous multiple of 10) that holds it.
pub fn temp_axis(points: &[(f32, u8)]) -> (f32, f32) {
    let (mut lo, mut hi) = (TEMP_MIN, TEMP_DEFAULT_MAX);
    for &(temp, _) in points {
        if temp < lo {
            lo = (temp.max(0.0) / 10.0).floor() * 10.0;
        }
        if temp > hi {
            hi = (temp / 20.0).ceil() * 20.0;
        }
    }
    (lo, hi)
}

/// Plot rectangle (from the window's layout) to temperature, on the default axes.
#[cfg(test)]
pub fn temp_of_x(x: f32, plot: Rect) -> f32 {
    temp_of_x_in(x, plot, TEMP_MIN, TEMP_MAX)
}

/// [`temp_of_x`] on an axis of its own.
pub fn temp_of_x_in(x: f32, plot: Rect, lo: f32, hi: f32) -> f32 {
    if plot.w <= 0.0 {
        return lo;
    }
    lo + (x - plot.x) / plot.w * (hi - lo)
}

/// Plot rectangle to duty.
pub fn duty_of_y(y: f32, plot: Rect) -> f32 {
    if plot.h <= 0.0 {
        return 0.0;
    }
    (plot.bottom() - y) / plot.h * 100.0
}

/// Temperature to x in the plot rectangle, on the default axes.
#[cfg(test)]
pub fn x_of_temp(temp: f32, plot: Rect) -> f32 {
    x_of_temp_in(temp, plot, TEMP_MIN, TEMP_MAX)
}

/// [`x_of_temp`] on an axis of its own.
pub fn x_of_temp_in(temp: f32, plot: Rect, lo: f32, hi: f32) -> f32 {
    plot.x + (temp - lo) / (hi - lo) * plot.w
}

/// Duty to y in the plot rectangle (0 % at the bottom).
pub fn y_of_duty(duty: u8, plot: Rect) -> f32 {
    plot.bottom() - f32::from(duty) / 100.0 * plot.h
}

/// The point under `(x, y)` (window px), within a pointer's reach, or `None`, on the default
/// axes.
#[cfg(test)]
pub fn point_at(points: &[(f32, u8)], plot: Rect, x: f32, y: f32) -> Option<usize> {
    point_at_in(points, plot, x, y, TEMP_MIN, TEMP_MAX)
}

/// [`point_at`] on an axis of its own.
pub fn point_at_in(points: &[(f32, u8)], plot: Rect, x: f32, y: f32, lo: f32, hi: f32) -> Option<usize> {
    const REACH: f32 = 8.0;
    points.iter().position(|&(temp, duty)| {
        let px = x_of_temp_in(temp, plot, lo, hi);
        let py = y_of_duty(duty, plot);
        (px - x).hypot(py - y) <= REACH
    })
}

/// Half a degree, the temperature snap grid.
pub fn snap_temp(temp: f32) -> f32 {
    (temp * 2.0).round() / 2.0
}

/// One percent, the duty snap grid, clamped to 0..=100.
pub fn snap_duty(duty: f32) -> u8 {
    duty.round().clamp(0.0, 100.0) as u8
}

/// Where dragging point `i` to `(temp, duty)` lands, on the default axes.
#[cfg(test)]
pub fn drag_point(points: &[(f32, u8)], i: usize, temp: f32, duty: f32) -> (f32, u8) {
    drag_point_in(points, i, temp, duty, TEMP_MIN, TEMP_MAX)
}

/// [`drag_point`] on an axis of its own: duty snapped to one percent and clamped to 0..=100,
/// temperature snapped to half a degree and clamped to the axis, and then kept strictly between
/// the point's neighbours (the neighbours win over the grid: when they are closer than one snap
/// step, the temperature stays where it is).
pub fn drag_point_in(
    points: &[(f32, u8)],
    i: usize,
    temp: f32,
    duty: f32,
    lo: f32,
    hi: f32,
) -> (f32, u8) {
    let Some(old) = points.get(i) else {
        return (lo, 0);
    };
    let duty = snap_duty(duty);
    let temp = snap_temp(temp.clamp(lo, hi));
    let before = if i == 0 { f32::NEG_INFINITY } else { points[i - 1].0 + 0.5 };
    let after = if i + 1 == points.len() { f32::INFINITY } else { points[i + 1].0 - 0.5 };
    let temp = if before > after { old.0 } else { temp.clamp(before, after) };
    (temp, duty)
}

/// A new point at `(temp, duty)` (snapped), on the default axes: its place in the list and its
/// value, or `None` when it would not sit strictly between its neighbours.
#[cfg(test)]
pub fn insert_point(points: &[(f32, u8)], temp: f32, duty: f32) -> Option<(usize, (f32, u8))> {
    insert_point_in(points, temp, duty, TEMP_MIN, TEMP_MAX)
}

/// [`insert_point`] on an axis of its own.
pub fn insert_point_in(
    points: &[(f32, u8)],
    temp: f32,
    duty: f32,
    lo: f32,
    hi: f32,
) -> Option<(usize, (f32, u8))> {
    let temp = snap_temp(temp.clamp(lo, hi));
    let duty = snap_duty(duty);
    let index = points.partition_point(|&(point_temp, _)| point_temp < temp);
    let before = if index == 0 { f32::NEG_INFINITY } else { points[index - 1].0 };
    let after = if index == points.len() { f32::INFINITY } else { points[index].0 };
    (before < temp && temp < after).then_some((index, (temp, duty)))
}

/// The list without point `i`; `None` when it would leave fewer than two points or `i` is out
/// of range.
pub fn remove_point(points: &[(f32, u8)], i: usize) -> Option<Vec<(f32, u8)>> {
    if points.len() <= 2 || i >= points.len() {
        return None;
    }
    let mut out = points.to_vec();
    out.remove(i);
    Some(out)
}

/// The point nearest `temp`, or the last one: what a profile opens with selected.
pub fn nearest_point(points: &[(f32, u8)], temp: f32) -> Option<usize> {
    if points.is_empty() {
        return None;
    }
    if temp.is_nan() {
        return Some(points.len() - 1);
    }
    Some(
        points
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                (a.0 - temp).abs().total_cmp(&(b.0 - temp).abs())
            })
            .map_or(points.len() - 1, |(i, _)| i),
    )
}

/// The curve's duty at `temp`: straight lines between the points, held flat at the ends.
/// Fewer than one point, or a NaN temperature, gives NaN.
pub fn duty_at(points: &[(f32, u8)], temp: f32) -> f32 {
    if points.is_empty() || temp.is_nan() {
        return f32::NAN;
    }
    if temp <= points[0].0 {
        return f32::from(points[0].1);
    }
    let last = points[points.len() - 1];
    if temp >= last.0 {
        return f32::from(last.1);
    }
    for pair in points.windows(2) {
        let (t0, d0) = (pair[0].0, f32::from(pair[0].1));
        let (t1, d1) = (pair[1].0, f32::from(pair[1].1));
        if temp >= t0 && temp <= t1 {
            let f = (temp - t0) / (t1 - t0);
            return d0 + f * (d1 - d0);
        }
    }
    f32::from(last.1)
}

/// A temperature as the window writes it: "57.7 \u{b0}C", or an em dash when there is none.
#[cfg(test)]
pub fn temp_text(value: f32) -> String {
    if value.is_nan() {
        "\u{2014}".to_string()
    } else {
        format!("{value:.1} \u{b0}C")
    }
}

/// A duty in percent as the window writes it: "39 %", or an em dash when there is none.
#[cfg(test)]
pub fn pct_text(value: f32) -> String {
    if value.is_nan() {
        "\u{2014}".to_string()
    } else {
        format!("{value:.0} %")
    }
}

// ---- small shared rules -----------------------------------------------------------------------

/// Splits the host's wheel delta (`notches × WHEEL_LINE`, a touchpad's device fractions
/// included) into whole notches to step a number field by, and the fraction kept for the next
/// turn. A wheel reports whole multiples; a touchpad's halves and quarters accumulate until a
/// whole notch is reached.
pub fn wheel_notches(dy: f32, remainder: f32) -> (f32, f32) {
    let total = dy / WHEEL_LINE + remainder;
    if !total.is_finite() {
        return (0.0, 0.0);
    }
    let whole = total.trunc();
    (whole, total - whole)
}

/// The wall clock in milliseconds since the Unix epoch.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A profile sensor's current temperature: the built-ins by field, custom sensors by name.
pub fn sensor_value(status: &StatusBlock, sensor: &str) -> f32 {
    match sensor {
        SOURCE_CPU_PACKAGE => status.cpu_package,
        SOURCE_GPU_CORE => status.gpu_core,
        _ => status
            .sensors()
            .find(|(name, _)| *name == sensor)
            .map_or(f32::NAN, |(_, value)| value),
    }
}

/// Whether Apply may fire: only with unsaved changes. The button is not there otherwise, and
/// this is the rule its activation checks too.
pub fn apply_enabled(pending: &Pending) -> bool {
    !pending.is_empty()
}

/// Keep saved entries and give each missing physical header a BIOS entry for the editor.
pub fn expand_channels(mut channels: Vec<Channel>, board: Option<&BoardDescription>) -> Vec<Channel> {
    if let Some(board) = board {
        for i in 0..board.headers.len().min(CHANNEL_COUNT) {
            let index = i as u8;
            if channels.iter().all(|channel| channel.index != index) {
                channels.push(Channel { index, name: spare_name(i), profile: None, min_duty: 0, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true });
            }
        }
    }
    channels.sort_by_key(|channel| channel.index);
    channels
}

// ---- the page grids ---------------------------------------------------------------------------

/// The sizes of the Overview's tiles.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TilePlan {
    pub big_h: f32,
    pub small_h: f32,
    pub gap: f32,
    /// Columns of small tiles.
    pub cols: usize,
    /// The tight sizes: no drift caption, and small tiles without a sparkline beside their kind.
    pub tight: bool,
}

/// The height the fan card needs: its caption row, eight one-line rows and a margin.
pub fn fan_min(headers: usize) -> f32 {
    if headers == 0 { 0.0 } else { 24.0 + headers as f32 * 22.0 + 6.0 }
}

/// Which tile sizes the Overview uses: the largest that leaves the fan card [`fan_min`] of the
/// `avail` height below the banner. Roomy (100 and 88) wants a page 640 wide, compact (76 and
/// 64) 560; tight (60 and 62) always fits what it can. Small tiles take four columns from 700
/// wide, or as soon as more than four would otherwise need a second row.
pub fn tile_plan(width: f32, avail: f32, sensors: usize, headers: usize) -> TilePlan {
    let need = |big: f32, small: f32, gap: f32, cols: usize| {
        big + gap + sensors.div_ceil(cols.max(1)) as f32 * (small + gap)
    };
    let room = (avail - fan_min(headers)).max(0.0);
    let four = width >= 700.0 || sensors > 4;
    let cols = if four { 4 } else { 2 };
    for (least_width, big, small, gap) in [(640.0, 100.0, 88.0, 10.0), (560.0, 76.0, 64.0, 8.0)] {
        if width >= least_width && need(big, small, gap, cols) <= room {
            return TilePlan { big_h: big, small_h: small, gap, cols, tight: false };
        }
    }
    TilePlan { big_h: 60.0, small_h: 62.0, gap: 8.0, cols: sensors.div_ceil(2).clamp(4, 8), tight: true }
}

/// The fan card's grid: where its caption row ends and how tall its rows are.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FanGrid {
    pub head_h: f32,
    pub rows_y: f32,
    pub row_h: f32,
    /// Rows tall enough for a name over its header's own name.
    pub two_line: bool,
    pub compact: bool,
}

/// The fan card's rows: as tall as the card leaves, between one line (18) and 42.
pub fn fan_grid(card: Rect, rows: usize) -> FanGrid {
    let compact = card.w - 32.0 < 640.0;
    let head_h = if compact { 24.0 } else { 34.0 };
    let row_h = ((card.h - head_h - 6.0) / rows.max(1) as f32).clamp(18.0, 42.0);
    FanGrid { head_h, rows_y: card.y + head_h, row_h, two_line: row_h >= 38.0, compact }
}

/// Where a fan row's parts are, across the row.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FanCols {
    /// The name's column, from the row's left (after the fan's icon).
    pub name_w: f32,
    pub chip_x: f32,
    /// The most a chip may take.
    pub chip_w: f32,
    pub bar_x: f32,
    pub bar_w: f32,
    /// The right edge of the duty ("44 %").
    pub pct_r: f32,
    /// The right edge of the speed ("1110 rpm", "no tach" or a dash).
    pub rpm_r: f32,
}

/// A fan row's columns: the name, the chip of what drives it, the duty bar, the duty and the
/// speed. A row under 640 wide is compact: shorter columns.
pub fn fan_cols(row: Rect) -> FanCols {
    let compact = row.w < 640.0;
    let name_w = if compact { 120.0 } else { 168.0 };
    let chip_x = row.x + 30.0 + name_w;
    let chip_w = if compact { 128.0 } else { 168.0 };
    let rpm_r = row.right() - 18.0;
    let pct_r = rpm_r - 80.0;
    let bar_x = chip_x + chip_w + 12.0;
    FanCols { name_w, chip_x, chip_w, bar_x, bar_w: pct_r - 56.0 - bar_x, pct_r, rpm_r }
}

/// The fans page's columns.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FansCols {
    pub name_x: f32,
    pub name_w: f32,
    pub prof_x: f32,
    pub prof_w: f32,
    pub min_x: f32,
    pub min_w: f32,
    pub tach_x: f32,
    pub tach_w: f32,
    pub reading_w: f32,
    /// The right edge of the live reading.
    pub rpm_r: f32,
    pub compact: bool,
}

/// The fans page's columns for a page `width` wide whose left edge is `left`.
pub fn fans_cols(left: f32, width: f32) -> FansCols {
    let compact = width < 700.0;
    let name_x = left + 22.0;
    let gap = if compact { 8.0 } else { 12.0 };
    let name_w = if compact { 105.0 } else { 146.0 };
    let prof_x = name_x + name_w + gap;
    let prof_w = if compact { 108.0 } else { 146.0 };
    let rpm_r = left + width - 30.0;
    let reading_w = if compact { 60.0 } else { 72.0 };
    let tach_w = if compact { 56.0 } else { 72.0 };
    FansCols {
        name_x,
        name_w,
        prof_x,
        prof_w,
        min_x: prof_x + prof_w + gap,
        min_w: if compact { 72.0 } else { 84.0 },
        tach_x: rpm_r - reading_w - tach_w - 8.0,
        tach_w,
        reading_w,
        rpm_r,
        compact,
    }
}

/// The Identify button of a fans row: as wide as its longest label, so the row does not shift
/// while it counts down, and right of the room the reading needs. `None` when it would crowd
/// the minimum field (and, on a wide page, the pump's note).
pub fn identify_rect(cols: &FansCols, cy: f32, button_w: f32) -> Option<Rect> {
    let x = cols.tach_x - 8.0 - button_w;
    let clear = cols.min_x + cols.min_w + if cols.compact { 16.0 } else { 40.0 };
    (x > clear).then(|| Rect::new(x, cy - 14.0, button_w, 28.0))
}

/// The live speed column of a Fans row.
pub fn reading_rect(cols: &FansCols, row: Rect) -> Rect {
    Rect::new(cols.rpm_r - cols.reading_w, row.y, cols.reading_w, row.h)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn outgoing_is_retained_only_after_overflow_without_changing_window_stats() {
        let mut history = History::new(4);
        assert_eq!(history.outgoing(), None);
        for value in [10.0, 51.0, 52.0, 53.0] {
            history.push(value);
            assert_eq!(history.outgoing(), None);
        }
        assert_eq!(history.len(), 4);

        // Overflowing retains the evicted outlier for the left-edge slide while keeping
        // len, ago, drift and span strictly over the active window.
        history.push(54.0);
        assert_eq!(history.outgoing(), Some(10.0));
        assert_eq!(history.len(), 4);
        assert_eq!(history.at(0), Some(51.0));
        assert_eq!(history.ago(3), Some(51.0));
        assert_eq!(history.ago(4), None);
        assert_eq!(history.drift(3), Some(3.0));
        assert_eq!(history.span(), Some((50.0, 55.0)));

        // A NaN evicted from the left overwrites the previous finite outgoing value.
        let mut gapped = History::new(3);
        for value in [40.0, f32::NAN, 50.0, 51.0] {
            gapped.push(value);
        }
        assert_eq!(gapped.outgoing(), Some(40.0));
        gapped.push(52.0);
        assert!(gapped.outgoing().is_some_and(f32::is_nan));
        assert_eq!(gapped.len(), 3);
        assert_eq!(gapped.span(), Some((49.0, 53.0)));
    }

    #[test]
    fn full_capacity_history_keeps_one_outgoing_reading() {
        let mut history = History::new(HISTORY);
        for i in 0..HISTORY {
            history.push(40.0 + i as f32 * 0.1);
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history.outgoing(), None);

        history.push(60.0);
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history.outgoing(), Some(40.0));
        assert_eq!(history.at(0), Some(40.1));
        assert_eq!(history.ago(0), Some(60.0));
    }
}
