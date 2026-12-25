//! The engine process's state machine, apart from Windows: when to take a fan, when to write it,
//! when to give it back to the BIOS, and what the status block says. The hardware sits behind
//! [`Board`], so every rule here is tested against a fake board without touching a chip.
//!
//! The rules:
//! - A header is *taken* (its BIOS default saved, LHM's `SaveDefaultFanControl`) right before its
//!   first write, and *given back* (BIOS auto) when its profile is removed, on pause, when Fan
//!   Control starts, and on exit. Nothing is written to a header that has no profile.
//! - A taken header is written only when its duty changed, after a resume from sleep, or when
//!   the chip says the BIOS has it again (its manual bit cleared). A write costs about 100 ms of
//!   handshake on this chip, so writing every header every tick is not an option.
//! - The first eligible control tick runs every assigned profile. An input never seen valid
//!   immediately sends only dependent profiles to full duty.
//! - While Fan Control runs, every fan stays with it: two controllers on one chip fight. It is
//!   looked for every tick, but a race remains: if Fan Control's first write lands within that
//!   tick, its library saves mdfan's manual state as the "BIOS default" and may leave that header
//!   manual when Fan Control later exits. Pause or exit mdfan before starting Fan Control.
//! - A header that could not be given back (a busy bus, a failed call) is retried every
//!   [`RELEASE_RETRY`] while the engine is not controlling, and the status says so.
//! - A failing write or restore is logged when it starts failing, when its error changes and when
//!   it works again, not every tick.
//! - A *hold* (`MSG_HOLD`) puts a fixed duty in place of a header's curve for a short lease,
//!   for calibration and measurement. The curve keeps running unseen, so the end of a hold is
//!   one write of the curve's duty. A hold never takes a header that has no profile and never
//!   keeps one manual: giving the fans back drops every hold, and [`Daemon::end_holds`] ends
//!   them each tick when the lease is over, the header's curve is at its failsafe, a
//!   temperature reading is missing or one is at [`HOLD_MAX_C`]. Only a control tick, which
//!   has just checked all that, puts a held duty on a fan.
//! - A fan a hold may have stopped restarts at full duty before its curve has it again, also
//!   when the fans were given back in between. After [`HOLD_MAX_C`] the held fans, and any that
//!   still need that restart, stay at full duty and no hold is taken until the temperatures are
//!   below [`HOLD_COOL_C`].

use std::time::{Duration, Instant};

use fanctl_core::board::{BoardDescription, BoardIdentity, Header, HeaderRole};
use fanctl_core::config::{CHANNEL_COUNT, Config, named_revision};
use fanctl_core::configurations::Name;
use fanctl_core::control::{HOLD_SECONDS, IDENTIFY_SECONDS};
use fanctl_core::history::{self, HistoryBlock, Names, Sample};
use fanctl_core::status::{AFTER_HOLD, EngineState, HELD, StatusBlock};
use fanctl_engine::{ChannelCommand, Engine, Inputs, TickOutput, fill_status};
use fanctl_hw::chip::{Snapshot, pwm_percent};

/// How often a header that could not be given back is tried again while not controlling. Each
/// try may wait up to a second for the bus, so not every tick.
pub const RELEASE_RETRY: Duration = Duration::from_secs(5);
/// Waiting for the bus before giving a fan back: the longest wait, since it may be the last chance.
pub const RESTORE_WAIT: Duration = Duration::from_secs(1);
/// Windows allows about two seconds for a suspend notification. Every hand-back attempt,
/// including retries, shares this deadline before the engine acknowledges.
pub const SUSPEND_BUDGET: Duration = Duration::from_millis(1500);
/// How long a write or restore error stays in the status message.
const ERROR_SHOWN_FOR: Duration = Duration::from_secs(30);
const STALL_GRACE: Duration = Duration::from_secs(15);
const STALL_FOR: Duration = Duration::from_secs(10);
const RECOVERY_FOR: Duration = Duration::from_secs(5);
/// A driven fan that reads 0 RPM for this long gets its Start again, and how often at most.
const STILL_FOR: Duration = Duration::from_secs(5);
const START_AGAIN_EVERY: Duration = Duration::from_secs(30);
/// Starts given again within this long of each other are logged once.
const START_AGAIN_LOGGED: Duration = Duration::from_secs(600);
const IDENTIFY_DURATION: Duration = Duration::from_secs(IDENTIFY_SECONDS as u64);
pub const IDENTIFY_POLL_MS: u32 = 500;
const HOLD_LEASE: Duration = Duration::from_secs(HOLD_SECONDS as u64);
/// How long a fan that a hold may have stopped runs at full duty before its curve takes over,
/// or the Duration set for its start when that is longer.
const HOLD_RESTART: Duration = Duration::from_secs(2);
/// How much longer than that a fan that still reads 0 RPM gets, and how often it is looked at.
const HOLD_RESTART_MORE: Duration = Duration::from_secs(8);
const HOLD_RESTART_LOOK: Duration = Duration::from_secs(1);
/// Every hold ends when the CPU or the GPU reads this.
const HOLD_MAX_C: f32 = fanctl_engine::CRITICAL_TEMP as f32;
/// Holds are taken again, and the headers held then are back on their curves, once the CPU and
/// the GPU read less than this.
const HOLD_COOL_C: f32 = 90.0;

/// Whether the CPU or the GPU reads [`HOLD_MAX_C`] or more.
fn at_limit(inputs: &Inputs) -> bool {
    [inputs.cpu_package, inputs.gpu_core].into_iter().flatten().any(|temp| temp >= HOLD_MAX_C)
}

struct Identify {
    channel: usize,
    deadline: Instant,
    spinning: bool,
}

/// A header whose duty a hold has taken from its curve.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Held {
    Hold {
        /// Percent, before the pump minimum.
        duty: u8,
        deadline: Instant,
        /// Asked to end. The next tick ends it, with a reading of the fan to go by.
        ended: bool,
        /// The raw value the header had before the hold; `None` when it had none.
        before: Option<u8>,
        /// The fan cannot be taken to run as before the hold: it was stopped or had no
        /// command then, or the hold commanded less.
        unsure: bool,
    },
    /// The hold is over and the fan runs at full duty before its curve has it again.
    Full {
        /// When to look whether the fan turns, [`HOLD_RESTART`] or the longer Duration after the
        /// first write of it that succeeded, and when to wait for that no longer.
        wait: Option<(Instant, Instant)>,
        /// A temperature ended the hold or came during the restart, so it lasts until that is
        /// over. Else the fan rests, or its speed is unknown, and has to start.
        hot: bool,
    },
}

#[derive(Clone, Copy, Default)]
struct StallWatch {
    taken_at: Option<Instant>,
    since: Option<Instant>,
    stalled: bool,
    /// Since when the fan stands still although it is driven, when it last got its Start again
    /// for that, and whether it has not turned since.
    still: Option<Instant>,
    started_at: Option<Instant>,
    starting: bool,
}

impl StallWatch {
    /// Whether a fan that stands `still` is due its Start again.
    fn wants_start(&mut self, now: Instant, still: bool) -> bool {
        if !still {
            self.still = None;
            return false;
        }
        now.duration_since(*self.still.get_or_insert(now)) >= STILL_FOR
            && self.started_at.is_none_or(|at| now.duration_since(at) >= START_AGAIN_EVERY)
    }

    /// Returns true on the transition into a stall.
    fn observe(&mut self, now: Instant, rpm: Option<u16>, duty: u8, identifying: bool) -> bool {
        let eligible = !identifying
            && self.taken_at.is_some_and(|at| now.duration_since(at) >= STALL_GRACE);
        let qualifying = eligible && if self.stalled {
            rpm.is_some_and(|rpm| rpm > 0)
        } else {
            rpm == Some(0) && duty >= percent_to_raw(30)
        };
        if !qualifying {
            self.since = None;
            return false;
        }
        let duration = if self.stalled { RECOVERY_FOR } else { STALL_FOR };
        if now.duration_since(*self.since.get_or_insert(now)) >= duration {
            self.since = None;
            self.stalled = !self.stalled;
            return self.stalled;
        }
        false
    }
}

pub struct StallAlert {
    pub pump: bool,
    pub fan: String,
}

impl StallAlert {
    pub fn title(&self) -> &'static str {
        if self.pump { "The pump has stopped" } else { "A fan has stalled" }
    }
}

/// What the engine needs from the machine. Every call is short: the real board takes the ISA
/// bus mutex inside each one, as LibreHardwareMonitor does per batch.
pub trait Board {
    type Saved;

    /// CPU package °C, `None` when the read failed.
    fn cpu_temp(&mut self) -> Option<f32>;
    /// GPU core °C, `None` when the read failed.
    fn gpu_temp(&mut self, now: Instant) -> Option<f32>;
    fn recover_gpu(&mut self) -> Result<Option<u32>, String>;
    /// None hands back only fans taken by this process.
    fn gpu_fans(&mut self, duty: Option<u8>) -> Result<(), String>;
    /// Every header's RPM, PWM and control mode; `None` when the bus was busy.
    fn snapshot(&mut self) -> Option<Snapshot>;
    /// Under one bus lock, save into an empty restore slot (or replace the slot when `resave`,
    /// after the firmware took the header back), then issue the manual command. The slot changes
    /// only once a fresh save succeeded, so a failure before that keeps the earlier save and
    /// with it the hand-back that clears the durable record.
    /// Checks for Fan Control again once the bus lock is held, right before writing: the lock
    /// wait can last 250 ms.
    fn write(&mut self, channel: usize, raw: u8, saved: &mut Option<Self::Saved>, resave: bool) -> Result<(), WriteFailure>;
    /// Monotonic time after a write, on the same clock as the tick.
    fn write_completed_at(&self, tick: Instant) -> Instant {
        Instant::now().max(tick)
    }
    /// Hand one header back to BIOS auto, using its saved state, waiting at most `wait` for
    /// the bus.
    fn restore(&mut self, channel: usize, saved: &Self::Saved, wait: Duration) -> Result<(), String>;
    /// Whether Fan Control is running.
    fn fan_control_running(&mut self) -> Option<bool>;
    /// Under the bus lock, hand back every header an earlier process recorded in the durable
    /// pending mask: release it to automatic mode, confirm that by readback, then clear its
    /// record. With records present, Fan Control is checked under the lock first; while it runs
    /// or cannot be ruled out nothing is written. One outcome per recorded index.
    fn reconcile_recorded(&mut self) -> Result<Reconciled, ReconcileError>;
}

/// Why a manual write did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFailure {
    /// Fan Control is running, or the process scan was incomplete, under the bus lock. Nothing
    /// was saved or written.
    FanControl(Option<bool>),
    Hardware(String),
}

impl From<String> for WriteFailure {
    fn from(error: String) -> Self {
        WriteFailure::Hardware(error)
    }
}

/// One outcome per header index found in the durable pending mask.
pub type Reconciled = Vec<(usize, Result<(), String>)>;

/// How [`Daemon::stop`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The hand-back ran to its end, whatever it could confirm.
    Clean,
    /// The hand-back panicked; the retry confirmed every recorded header on BIOS control.
    PanicRecovered,
    /// The hand-back panicked and the retry left a header unconfirmed or could not check.
    PanicUnconfirmed,
}

/// Why reconciliation did not hand anything back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileError {
    /// Not attempted, nothing written; retried later (the bus was busy, or Fan Control is
    /// running or could not be ruled out).
    Deferred(String),
    /// The recovery records could not be read.
    Failed(String),
}

/// Hand-back records left by an earlier engine or recovery run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Recovery {
    /// Not checked yet: nothing is written before the first check.
    Unchecked,
    /// The check was deferred for this reason; still nothing is written, and it is retried.
    Waiting(String),
    Clear,
    /// These header bits could not be confirmed on BIOS control: no manual writes at all.
    Needed { headers: u32, why: String },
}

pub const RECOVERY_COMMAND: &str = "exit mdfan from the tray, then run `fanctl-poc release all` as administrator";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// From the tray or the window.
    User,
    /// Fan Control is running; control resumes by itself when it exits.
    FanControl,
    ScanFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Unsupported,
    AwaitingConfig,
    /// Waiting for the first eligible control tick, after a start or a Resume: not before every
    /// header recorded by an earlier process is confirmed on BIOS control.
    Starting,
    Controlling,
    /// No fan taken; the engine still computes, so its values stay live.
    Paused(Pause),
}

/// Something asked of the engine between ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Identify(usize),
    /// Hold a header at this duty in percent, renewing its lease; `None` ends the hold.
    Hold(usize, Option<u8>),
    Pause,
    Resume,
    /// The machine woke up: the chip may have lost manual mode, so write every taken header.
    ResumedFromSleep,
    Suspending,
}

/// A loaded configuration with its file time and selected name, or why the selected file was refused.
pub type ConfigLoad = Result<(Config, u64, Name), String>;

/// Use the same curve and hysteresis implementation without reserving a
/// motherboard channel or injecting GPU data into the board status layout.
fn gpu_curve(config: &Config) -> Option<Engine> {
    let name = config.nvidia_profile.as_ref()?;
    let profile = config.profiles.iter().find(|p| &p.name == name && p.sensor == fanctl_core::config::SOURCE_GPU_CORE)?;
    let mut isolated = Config::generic();
    isolated.poll_interval_ms = config.poll_interval_ms;
    isolated.sensors.clear();
    isolated.profiles = vec![profile.clone()];
    isolated.channels.truncate(1);
    isolated.channels[0].profile = Some(name.clone());
    isolated.channels[0].min_duty = 0;
    Some(Engine::new(&isolated))
}

/// From this GPU temperature its fans run at full duty whatever the curve says, until it falls to
/// [`GPU_COOL`]: without the gap a card settling here would flip between the two every few ticks.
const GPU_HOT: f32 = 75.0;
const GPU_COOL: f32 = 70.0;

fn gpu_hot(was: bool, temp: f32) -> bool {
    temp >= GPU_HOT || (was && temp > GPU_COOL)
}

pub struct Daemon<B: Board> {
    board: B,
    description: Option<&'static BoardDescription>,
    engine: Engine,
    gpu_curve: Option<Engine>,
    /// The GPU reached [`GPU_HOT`] and has not been read at [`GPU_COOL`] or below since. It
    /// follows valid readings in every mode, and nothing else clears it: a reload, a pause, sleep
    /// or a missing reading says nothing about the card having cooled.
    gpu_hot: bool,
    gpu_checked: bool,
    /// A GPU fan may be under manual control: a hand-back is due once no duty is wanted.
    gpu_pending: bool,
    /// The last GPU command was not confirmed: no duty is sent before a confirmed hand-back.
    gpu_blocked: bool,
    /// What the window and the tray show. Kept through the hand-backs between failing duties,
    /// until a duty succeeds or none is wanted.
    gpu_error: Option<String>,
    config: Config,
    tray_samples: Vec<crate::tray::numbers::Sample>,
    config_mtime: u64,
    config_error: Option<String>,
    mode: Mode,
    /// [`Mode::Starting`] was entered by a Resume; "resumed" is logged once it takes control.
    resuming: bool,
    suspended: bool,
    started: Instant,
    /// The BIOS default of each taken header; `Some` means taken.
    saved: [Option<B::Saved>; CHANNEL_COUNT],
    /// The last raw value written to each taken header.
    last_raw: [Option<u8>; CHANNEL_COUNT],
    /// A write, rollback or restore failed after the last mode read: the sampled mode and PWM
    /// may be stale, so ownership is published as unconfirmed until a fresh read.
    unverified: [bool; CHANNEL_COUNT],
    identify: Option<Identify>,
    /// Headers a hold has taken from their curve. Only under control, and only headers with
    /// a profile.
    held: [Option<Held>; CHANNEL_COUNT],
    /// The GPU has had a reading: a hold needs one from then on, as it always needs the CPU's.
    gpu_seen: bool,
    /// A temperature was at [`HOLD_MAX_C`] and is not below [`HOLD_COOL_C`] yet.
    hold_hot: bool,
    /// A hand-back cut this header's hold or restart short, and whether its fan may stand still
    /// for that. Once its curve has it, it runs at full duty while `hold_hot` lasts, and a fan
    /// that may stand still gets its restart.
    cut_short: [Option<bool>; CHANNEL_COUNT],
    stalls: [StallWatch; CHANNEL_COUNT],
    alerts: [Option<StallAlert>; CHANNEL_COUNT],
    force_write: bool,
    last_release_retry: Option<Instant>,
    recovery: Recovery,
    last_recovery_try: Option<Instant>,
    /// Per header, the error it is failing with now (write or restore); `None` when fine.
    failing: [Option<String>; CHANNEL_COUNT],
    last_error: Option<(String, Instant)>,
    commands: [ChannelCommand; CHANNEL_COUNT],
    block: StatusBlock,
    history_last: Option<u32>,
    history_labels_dirty: bool,
    history_custom_changed: bool,
    ticks: u64,
    log: fn(&str),
}

/// Percent to the chip's PWM value: `round(percent * 2.55)`.
pub fn percent_to_raw(percent: u8) -> u8 {
    (f32::from(percent.min(100)) * 2.55).round() as u8
}

/// The raw value for a header, with the pump floor applied once more on top of the engine's.
fn duty_to_raw(header: Header, duty: u8) -> u8 {
    percent_to_raw(duty.max(header.min_duty()))
}

/// Whether a controlled header needs a write this tick: forced (after resume or taking control),
/// a new value, or the chip reports the BIOS has it again.
pub fn needs_write(force: bool, last_raw: Option<u8>, raw: u8, taken: bool, manual: Option<bool>) -> bool {
    force || last_raw != Some(raw) || (taken && manual == Some(false))
}

fn history_sample(
    inputs: &Inputs,
    output: &TickOutput,
    snapshot: Option<&Snapshot>,
    headers: &[Header],
    config: &Config,
) -> Sample {
    let mut sample = Sample::MISSING;
    sample.set_sensor(0, inputs.cpu_package);
    sample.set_sensor(1, inputs.gpu_core);
    // A derived sensor without valid inputs is missing in history, not its 100 °C fallback.
    for (index, ((_, value), valid)) in (history::RAW_SENSORS..history::SENSORS).zip(output.sensors.iter().zip(&output.sensor_valid)) {
        sample.set_sensor(index, value.filter(|_| *valid));
    }
    if let Some(snapshot) = snapshot {
        for (index, (header, reading)) in headers.iter().zip(&snapshot.channels).enumerate() {
            let channel = config.channels.iter().find(|channel| usize::from(channel.index) == index);
            let duty = reading.pwm_out.map(|raw| pwm_percent(raw) as f32);
            let rpm = reading.rpm.filter(|_| header.has_speed_signal(channel)).map(f32::from);
            sample.set_fan(index, duty, rpm);
        }
    }
    sample
}

/// What the latest mode read says about the headers mdfan does not control: BIOS control is
/// claimed only for headers read in automatic mode.
fn bios_text(headers: &[Header], snapshot: Option<&Snapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "header modes are unconfirmed (no reading).".into();
    };
    let manual: Vec<&str> = headers.iter().zip(&snapshot.channels).filter(|(_, reading)| reading.manual != Some(false)).map(|(header, _)| header.name).collect();
    if manual.is_empty() {
        "every header reads BIOS control.".into()
    } else {
        format!("{} read manual or unknown mode.", manual.join(", "))
    }
}

/// A fresh mode read settles a header whose last transaction left its state unknown.
fn observe_modes(unverified: &mut [bool; CHANNEL_COUNT], snapshot: Option<&Snapshot>) {
    let Some(snapshot) = snapshot else { return };
    for (unverified, reading) in unverified.iter_mut().zip(&snapshot.channels) {
        if reading.manual.is_some() {
            *unverified = false;
        }
    }
}

impl<B: Board> Daemon<B> {
    /// `config_error` is set when the file on disk was refused and `config` is the fallback.
    pub fn new(board: B, identity: &BoardIdentity, config: Config, config_mtime: u64, config_error: Option<String>, now: Instant, log: fn(&str)) -> Self {
        let mut block = StatusBlock { pid: std::process::id(), config_mtime, ..StatusBlock::default() };
        if config_error.is_none() { block.config_revision = config.revision(); }
        let description = identity.description;
        let headers = description.map_or(&[][..], |board| board.headers);
        block.set_board(&identity.name, headers.len());
        let mode = match identity.supported() {
            Ok(_) if config_error.is_some() => Mode::AwaitingConfig,
            Ok(_) => Mode::Starting,
            Err(error) => {
                block.state = EngineState::Failed as u32;
                block.set_message(&error);
                log(&error);
                Mode::Unsupported
            }
        };
        Daemon {
            board,
            description,
            engine: Engine::with_headers(&config, Some(headers)),
            gpu_curve: gpu_curve(&config),
            gpu_hot: false,
            gpu_checked: false,
            gpu_pending: false,
            gpu_blocked: false,
            gpu_error: None,
            config,
            tray_samples: Vec::new(),
            config_mtime,
            config_error,
            mode,
            resuming: false,
            suspended: false,
            started: now,
            saved: [const { None }; CHANNEL_COUNT],
            last_raw: [None; CHANNEL_COUNT],
            unverified: [false; CHANNEL_COUNT],
            identify: None,
            held: [None; CHANNEL_COUNT],
            gpu_seen: false,
            hold_hot: false,

            cut_short: [None; CHANNEL_COUNT],
            stalls: [StallWatch::default(); CHANNEL_COUNT],
            alerts: [const { None }; CHANNEL_COUNT],
            force_write: false,
            last_release_retry: None,
            recovery: Recovery::Unchecked,
            last_recovery_try: None,
            failing: [const { None }; CHANNEL_COUNT],
            last_error: None,
            commands: [ChannelCommand::default(); CHANNEL_COUNT],
            block,
            history_last: None,
            history_labels_dirty: false,
            history_custom_changed: false,
            ticks: 0,
            log,
        }
    }

    fn header_name(&self, channel: usize) -> &'static str {
        self.description.and_then(|board| board.headers.get(channel)).map_or("?", |header| header.name)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_millis(u64::from(self.config.poll_interval_ms))
    }

    /// Between temperature polls, service only the temporary Identify command and its tach.
    pub fn identify_tick(&mut self, now: Instant, unix_ms: u64) -> Option<StatusBlock> {
        let channel = self.identify.as_ref()?.channel;
        let headers = self.description?.headers;
        if self.suspended || self.mode != Mode::Controlling || self.config.poll_interval_ms <= IDENTIFY_POLL_MS {
            return None;
        }
        let snapshot = self.board.snapshot();
        observe_modes(&mut self.unverified, snapshot.as_ref());
        self.write_fans(now, headers, snapshot.as_ref(), Some(channel));
        self.fill_daemon_status(now, unix_ms, snapshot.as_ref());
        Some(self.block)
    }

    /// Whether a header is in manual mode under this engine.
    pub fn is_taken(&self, channel: usize) -> bool {
        self.saved.get(channel).is_some_and(Option::is_some)
    }

    pub fn set_files(&mut self, files: [Option<f32>; 16]) {
        self.engine.set_files(files);
    }

    /// A changed config file: applied at once (fan state survives where the profile did not
    /// change), or kept out with the error shown while the last good config stays in use.
    pub fn apply_config(&mut self, load: ConfigLoad) {
        match load {
            Ok((config, mtime, name)) => {
                self.identify = None;
                if self.mode == Mode::AwaitingConfig { self.mode = Mode::Starting; }
                self.history_custom_changed |= self.config.sensors != config.sensors;
                self.history_labels_dirty = true;
                self.engine.reconfigure(&config);
                self.gpu_curve = gpu_curve(&config);
                // Still assigned: the next tick sends its duty, or retries a hand-back.
                if self.gpu_curve.is_none() {
                    self.set_gpu(None);
                }
                self.block.config_revision = named_revision(config.revision(), name.as_str());

                self.config = config;
                self.config_mtime = mtime;
                self.block.config_mtime = mtime;
                if self.config_error.take().is_some() {
                    (self.log)("config accepted again");
                }
                (self.log)("config loaded");
            }
            Err(error) => {
                (self.log)(&format!("config refused, the last good one stays in use: {error}"));
                self.config_error = Some(error);
            }
        }
    }

    pub fn request(&mut self, request: Request, now: Instant) {
        if self.mode == Mode::Unsupported || (self.mode == Mode::AwaitingConfig && matches!(request, Request::Identify(_) | Request::Hold(..) | Request::Resume | Request::Pause)) {
            return;
        }
        if self.suspended && !matches!(request, Request::ResumedFromSleep | Request::Suspending) { return; }
        match request {
            Request::Hold(channel, duty) => self.hold(channel, duty, now),
            Request::Identify(channel) => {
                if self.mode == Mode::Controlling && self.identify.is_none()
                    && self.description.is_some_and(|board| channel < board.headers.len())
                {
                    self.identify = Some(Identify { channel, deadline: now + IDENTIFY_DURATION, spinning: false });
                    self.stalls[channel].since = None;
                    (self.log)(&format!("identify {}", self.header_name(channel)));
                }
            }
            Request::Pause => {
                if self.mode != Mode::Paused(Pause::User) {
                    let failures = self.release_all(now);
                    self.mode = Mode::Paused(Pause::User);
                    self.resuming = false;
                    (self.log)(&format!("paused: {failures} unconfirmed hand-backs"));
                }
            }
            Request::Resume => {
                if let Mode::Paused(_) = self.mode {
                    let running = self.board.fan_control_running();
                    if running != Some(false) {
                        self.yield_to_fan_control(now, running);
                    } else if self.may_control() {
                        self.take_control();
                        (self.log)("resumed");
                    } else {
                        // The tick keeps checking the records and takes control after that.
                        self.mode = Mode::Starting;
                        self.resuming = true;
                        (self.log)("resume requested: taking the fans once the headers recorded by an earlier process are confirmed on BIOS control");
                    }
                }
            }
            Request::Suspending => {
                self.suspended = true;
                let failures = self.release_before(now, Instant::now() + SUSPEND_BUDGET);
                (self.log)(&format!("suspend hand-back: {failures} unconfirmed headers"));
            }
            Request::ResumedFromSleep => {
                self.suspended = false;
                let kept: Vec<&str> = (0..CHANNEL_COUNT).filter(|&channel| self.is_taken(channel)).map(|channel| self.header_name(channel)).collect();
                if !kept.is_empty() {
                    (self.log)(&format!("{} stayed manual through sleep; their saves and recovery records are kept", kept.join(", ")));
                }
                self.engine = Engine::with_headers(&self.config, self.description.map(|b| b.headers));
                self.gpu_curve = gpu_curve(&self.config);
                self.force_write = true;
                self.stalls = [StallWatch::default(); CHANNEL_COUNT];
                (self.log)("resumed from sleep: checking ownership before the next write");
            }
        }
    }

    /// Starts, renews or changes a hold (`Some`), or asks it to end (`None`). Only for a
    /// header with a profile to return to, while this engine drives the fans.
    fn hold(&mut self, channel: usize, duty: Option<u8>, now: Instant) {
        let Some(duty) = duty else {
            if let Some(Some(Held::Hold { ended, .. })) = self.held.get_mut(channel) {
                *ended = true;
            }
            return;
        };
        if self.mode != Mode::Controlling || !self.commands.get(channel).is_some_and(|command| command.controlled) {
            return;
        }
        let Some(&header) = self.description.and_then(|board| board.headers.get(channel)) else { return };
        // Whoever renews a hold that ended for this must not get it back meanwhile.
        if let Some(why) = self.hold_barred(channel) {
            self.last_error = Some((format!("No hold now: {why}."), now));
            return;
        }
        let duty = duty.min(100);
        let configured = self.config.channels.iter().find(|c| usize::from(c.index) == channel);
        let raw = duty_to_raw(header.configured(configured), duty);
        // A hold asked to end and held again before the tick ended it goes on as one hold:
        // what it did to the fan so far still counts.
        // So does what one cut short did to it.
        let left = self.cut_short[channel].take() == Some(true);
        let (was, before, unsure) = match self.held[channel] {
            Some(Held::Hold { duty, ended, before, unsure, .. }) => ((!ended).then_some(duty), before, unsure),
            _ => (None, self.last_raw[channel], left),
        };
        let unsure = unsure || before.is_none_or(|before| before == 0 || raw < before);
        self.held[channel] = Some(Held::Hold { duty, deadline: now + HOLD_LEASE, ended: false, before, unsure });
        if was != Some(duty) {
            (self.log)(&format!("hold {} at {duty}%", header.name));
        }
    }

    /// Why no header may be held as of the last control tick.
    fn holds_barred(&self) -> Option<&'static str> {
        if self.hold_hot || [self.block.cpu_package, self.block.gpu_core].iter().any(|temp| *temp >= HOLD_MAX_C) {
            Some("a temperature reached 100 °C and is not below 90 °C yet")
        } else if self.hold_blind() {
            Some("a temperature reading is missing")
        } else {
            None
        }
    }

    fn hold_barred(&self, channel: usize) -> Option<&'static str> {
        self.holds_barred().or(self.commands[channel].failsafe.then_some("the curve's temperature input is missing or at 100 °C"))
    }

    /// Whether a temperature reading that a hold needs is missing.
    fn hold_blind(&self) -> bool {
        self.engine.source_missing(0) || (self.gpu_seen && self.engine.source_missing(1))
    }

    /// Whether a hold, or a restart after one, is over before the next poll: its control tick
    /// is due now. Polls can be five seconds apart.
    pub fn hold_due(&self, now: Instant) -> bool {
        self.mode == Mode::Controlling && !self.suspended && self.held.iter().flatten().any(|held| match *held {
            Held::Hold { deadline, ended, .. } => ended || now >= deadline,
            Held::Full { wait, hot } => !hot && wait.is_some_and(|(look, _)| now >= look),
        })
    }

    /// Ends the holds that are over: asked to end, not renewed, or on a header whose curve is
    /// at its failsafe, and all of them when a temperature reading is missing or one is at
    /// [`HOLD_MAX_C`]. The curve's state takes the fan to run as the curve left it, so a header
    /// that reads 0 RPM, or reads no speed after a hold that may have stopped it, first
    /// restarts at full duty, unless its curve wants it stopped. Until a temperature at the
    /// limit is over (`hold_hot`), every header that was held or needs that restart runs at full
    /// duty, whatever its curve asks for: an average or a slow response may not have seen it yet.
    fn end_holds(&mut self, now: Instant, headers: &[Header], snapshot: Option<&Snapshot>) {
        if self.held.iter().all(Option::is_none) && self.cut_short.iter().all(Option::is_none) {
            return;
        }
        // Every place below goes by this one flag, so no way a fan gets here can miss it.
        let hot = self.hold_hot;
        let all = if hot {
            Some("a temperature reached 100 °C")
        } else if self.hold_blind() {
            Some("a temperature reading is missing")
        } else {
            None
        };
        let mut reported = None;
        for channel in 0..CHANNEL_COUNT {
            let command = self.commands[channel];
            let wanted = command.applied_duty.is_some_and(|duty| duty > 0);
            let configured = self.config.channels.iter().find(|c| usize::from(c.index) == channel);
            let signal = headers.get(channel).is_some_and(|header| header.has_speed_signal(configured));
            let speed = snapshot.filter(|_| signal).and_then(|snapshot| snapshot.channels[channel].rpm);
            let (unsure, why) = match self.held[channel] {
                // Its profile was removed: this tick's writes give it back, unless Identify runs on it.
                Some(_) if !command.controlled => {
                    self.drop_hold(channel);
                    continue;
                }
                Some(Held::Full { mut wait, hot: before }) => {
                    let started = match &mut wait {
                        Some((look, last)) if now >= *look => {
                            // A reading that is missing now does not say that the fan turns.
                            let turns = !wanted || !signal || speed.is_some_and(|rpm| rpm > 0) || now >= *last;
                            if !turns { *look = (now + HOLD_RESTART_LOOK).min(*last); }
                            turns
                        }
                        _ => false,
                    };
                    let over = if before || hot { started && !hot && !command.failsafe } else { started || !wanted };
                    self.held[channel] = (!over).then_some(Held::Full { wait, hot: before || hot });
                    continue;
                }
                Some(Held::Hold { deadline, ended, unsure, .. }) => {
                    // No hold stands in for its own curve's failsafe either.
                    let forced = all.or(command.failsafe.then_some("the curve's temperature input is missing or at 100 °C"));
                    match forced {
                        Some(why) => {
                            reported.get_or_insert(why);
                            (unsure, why)
                        }
                        None if ended => (unsure, "ended by its sender"),
                        None if now >= deadline => (unsure, "not renewed"),
                        None => continue,
                    }
                }
                None if command.controlled => {
                    let Some(unsure) = self.cut_short[channel].take() else { continue };
                    if hot || (unsure && wanted && speed.is_none_or(|rpm| rpm == 0)) {
                        self.held[channel] = Some(Held::Full { wait: None, hot });
                        (self.log)(&format!("the hold on {} was cut short: {}", self.header_name(channel),
                            if hot { "full duty until the temperatures are down" } else { "restarting the fan at full duty" }));
                    }
                    continue;
                }
                None => continue,
            };
            let critical = hot || command.failsafe;
            let restart = speed.map_or(unsure, |rpm| rpm == 0) && wanted;
            self.held[channel] = (critical || restart).then_some(Held::Full { wait: None, hot: critical });
            (self.log)(&format!("hold on {} ended: {why}{}", self.header_name(channel),
                if critical { "; full duty until that is over" } else if restart { "; restarting the fan at full duty" } else { "" }));
        }
        if let Some(why) = reported {
            self.last_error = Some((format!("Holds ended: {why}."), now));
        }
    }

    /// The header goes back to the BIOS, and its hold with it. That is remembered until its
    /// curve has it again.
    fn drop_hold(&mut self, channel: usize) {
        let unsure = match self.held[channel].take() {
            Some(Held::Hold { unsure, .. }) => unsure,
            Some(Held::Full { .. }) => true,
            None => return,
        };
        self.cut_short[channel] = Some(unsure || self.cut_short[channel] == Some(true));
    }

    /// With the fans given back there is nothing to hold.
    fn drop_holds(&mut self) {
        if self.held.iter().any(Option::is_some) {
            (self.log)("holds ended: mdfan gave the fans back");
        }
        (0..CHANNEL_COUNT).for_each(|channel| self.drop_hold(channel));
    }
    /// Whether every header recorded by an earlier process is confirmed on BIOS control.
    fn may_control(&self) -> bool {
        self.recovery == Recovery::Clear
    }

    fn header_label(&self, channel: usize) -> String {
        match self.description.and_then(|board| board.headers.get(channel)) {
            Some(header) => header.name.to_string(),
            None => format!("header index {channel}"),
        }
    }

    /// Hands back the headers recorded in the durable pending mask by an earlier process (a
    /// forced exit leaves them manual, and the current configuration may not mention them).
    /// Until every one is confirmed, the engine makes no manual write.
    fn reconcile(&mut self, now: Instant) {
        self.last_recovery_try = Some(now);
        let count = self.description.map_or(0, |board| board.headers.len());
        let next = match self.board.reconcile_recorded() {
            Err(ReconcileError::Deferred(why)) => Recovery::Waiting(why),
            Err(ReconcileError::Failed(error)) => Recovery::Needed { headers: (0..count).fold(0, |mask, index| mask | (1 << index)), why: error },
            Ok(outcomes) => {
                let mut headers = 0u32;
                let mut why = None;
                for (index, outcome) in outcomes {
                    let name = self.header_label(index);
                    match outcome {
                        Ok(()) => (self.log)(&format!("{name}: left manual by an earlier process; verified automatic control")),
                        Err(error) => {
                            headers |= 1u32.checked_shl(index as u32).unwrap_or(0);
                            why.get_or_insert(format!("{name}: {error}"));
                        }
                    }
                }
                match why {
                    None => Recovery::Clear,
                    Some(why) => Recovery::Needed { headers: headers.max(1), why },
                }
            }
        };
        if next != self.recovery {
            match &next {
                Recovery::Needed { .. } => (self.log)(&format!("{}; no manual writes until it is confirmed", self.recovery_text(&next))),
                Recovery::Waiting(why) => (self.log)(&format!("headers recorded by an earlier process not checked yet ({why}); no manual writes until then")),
                Recovery::Clear if self.recovery != Recovery::Unchecked => (self.log)("recorded headers confirmed on BIOS control"),
                _ => {}
            }
        }
        self.recovery = next;
    }

    fn recovery_text(&self, recovery: &Recovery) -> String {
        let Recovery::Needed { headers, why } = recovery else { return String::new() };
        let names: Vec<String> = (0..32).filter(|index| headers & (1 << index) != 0).map(|index| self.header_label(index)).collect();
        // The command first: the status message holds 255 bytes.
        format!("Recovery needed: {RECOVERY_COMMAND}. No manual writes until then; retrying. Unconfirmed on BIOS control: {} ({why}).", names.join(", "))
    }

    fn take_control(&mut self) {
        if !self.may_control() {
            return;
        }
        self.mode = Mode::Controlling;
        self.force_write = true;
        self.identify = None;
        self.drop_holds();
        // The curves ticked on meanwhile and take their fans to turn. Nobody knows how the BIOS or
        // Fan Control left them.
        (0..CHANNEL_COUNT).for_each(|channel| self.engine.restart(channel));
        // It ticks only under control, so its response state is from before the break: start
        // from the current reading. `gpu_hot` follows readings throughout and is kept.
        self.gpu_curve = gpu_curve(&self.config);
    }

    /// The 500 ms config timer covers the gap between slow sensor polls. Resume still
    /// happens with fresh sensor readings at the next control tick.
    pub fn check_between_ticks(&mut self, now: Instant) {
        if !self.suspended && self.mode == Mode::Controlling && self.poll_interval() > Duration::from_secs(1)
        {
            let running = self.board.fan_control_running();
            if running != Some(false) { self.yield_to_fan_control(now, running); }
        }
    }

    fn yield_to_fan_control(&mut self, now: Instant, running: Option<bool>) {
        self.release_all(now);
        self.mode = Mode::Paused(if running.is_some() { Pause::FanControl } else { Pause::ScanFailed });
        self.resuming = false; // control returns by itself, with its own log line
        (self.log)(if running.is_some() { "Fan Control detected: yielding the fans" }
            else { "Process scan incomplete: yielding the fans until absence can be verified" });
    }

    /// One poll: Fan Control check, sensors, the engine, the writes, the status block.
    pub fn tick(&mut self, now: Instant, unix_ms: u64, history: Option<&HistoryBlock>) -> &StatusBlock {
        self.ticks += 1;
        let Some(description) = self.description else {
            self.block.tick = self.ticks;
            self.block.unix_ms = unix_ms;
            return &self.block;
        };

        if self.suspended {
            self.tray_samples.clear();
            self.release_all(now);
            self.block.tick = self.ticks;
            self.block.unix_ms = unix_ms;
            self.block.state = EngineState::Paused as u32;
            let kept: Vec<&str> = (0..CHANNEL_COUNT).filter(|&channel| self.is_taken(channel)).map(|channel| self.header_name(channel)).collect();
            if self.gpu_pending {
                self.block.set_message(&format!("Suspending: NVIDIA automatic control unconfirmed. {} motherboard hand-backs pending.", kept.len()));
            } else if kept.is_empty() {
                self.block.set_message("System suspending; mdfan has suspended manual writes.");
            } else {
                self.block.set_message(&format!("System suspending; {} could not be given back to the BIOS yet; retrying", kept.join(", ")));
            }
            for (channel, status) in self.block.channels.iter_mut().enumerate() {
                if self.saved[channel].is_some() {
                    status.manual = 2;
                }
                // Nothing is read, driven or held now.
                (status.identify, status.rpm_valid, status.applied_duty) = (0, 0, f32::NAN);
            }
            return &self.block;
        }

        // Only the recovery still holds control back: say so, and check it now rather than show
        // the reason of its last check. A user pause stays.
        if self.recovery != Recovery::Clear
            && matches!(self.mode, Mode::Paused(Pause::FanControl | Pause::ScanFailed))
            && self.board.fan_control_running() == Some(false)
        {
            self.mode = Mode::Starting;
            self.last_recovery_try = None;
            (self.log)("Fan Control is confirmed absent: taking the fans once the headers recorded by an earlier process are confirmed on BIOS control");
        }

        // Before any write: an earlier process's unconfirmed hand-backs.
        if self.recovery != Recovery::Clear
            && self.last_recovery_try.is_none_or(|at| now.duration_since(at) >= RELEASE_RETRY)
        {
            self.reconcile(now);
        }

        // Every tick: the sooner mdfan lets go, the smaller the window for a fight.
        let fan_control = self.board.fan_control_running();
        match (self.mode, fan_control) {
            (Mode::Starting | Mode::Controlling, Some(true) | None) => {
                self.yield_to_fan_control(now, fan_control);
            }
            (Mode::Paused(Pause::FanControl | Pause::ScanFailed), Some(false)) if self.may_control() => {
                self.take_control();
                (self.log)("Fan Control has exited: taking the fans again");
            }
            _ => {}
        }
        if self.mode != Mode::Controlling
            && (0..CHANNEL_COUNT).any(|channel| self.is_taken(channel))
            && self.last_release_retry.is_none_or(|at| now.duration_since(at) >= RELEASE_RETRY)
        {
            self.last_release_retry = Some(now);
            self.release_all(now);
        }

        let inputs = Inputs { cpu_package: self.board.cpu_temp(), gpu_core: self.board.gpu_temp(now) };
        if self.mode == Mode::Starting && self.may_control() {
            let resuming = std::mem::take(&mut self.resuming);
            if !resuming && !self.config.reads_source(fanctl_core::config::SOURCE_GPU_CORE) {
                (self.log)("the config reads no GPU temperature; taking the fans at once");
            }
            self.take_control();
            (self.log)(if resuming { "resumed" } else { "controlling" });
        }
        let elapsed = now.duration_since(self.started);
        let snapshot = self.board.snapshot();
        let board_temps = snapshot.as_ref().map_or([None; 3], |s| s.board_temps);
        let output = self.engine.tick_with_board(elapsed.as_secs_f64(), &inputs, &board_temps);
        let missing_file = self.config.sensors.iter().zip(&output.sensor_valid)
            .any(|(sensor, valid)| !valid && matches!(sensor.kind, fanctl_core::config::SensorKind::File { .. }));
        fill_status(output, &inputs, &mut self.block);
        for (i, sensor) in self.config.sensors.iter().take(self.block.sensors.len()).enumerate() {
            if !output.sensor_valid[i] && matches!(sensor.kind, fanctl_core::config::SensorKind::File { .. }) {
                self.block.sensors[i].value = f32::NAN;
            }
        }
        self.commands = output.channels;
        crate::tray::numbers::sample(&mut self.tray_samples, &self.config, &inputs, output);

        observe_modes(&mut self.unverified, snapshot.as_ref());
        // Round to the nearest second to absorb ordinary WM_TIMER jitter. Faster polls share
        // a bucket, and slower polls leave gaps. Neither path needs extra hardware reads.
        let second = ((elapsed + Duration::from_millis(500)).as_secs()) as u32;
        if let Some(history) = history
            && (self.history_last != Some(second) || self.history_labels_dirty)
        {
            let names = (self.history_last.is_none() || self.history_labels_dirty)
                .then(|| Names::from_config(&self.config, description.headers.iter().map(|header| header.name)));
            let names = if self.history_last.is_none() {
                history.reset(self.block.pid, names.as_ref().unwrap());
                None
            } else {
                names.as_ref()
            };
            let sample = history_sample(&inputs, output, snapshot.as_ref(), description.headers, &self.config);
            history.push(second, sample, names, self.history_custom_changed);
            self.history_last = Some(second);
            self.history_labels_dirty = false;
            self.history_custom_changed = false;
        }
        self.gpu_seen |= inputs.gpu_core.is_some_and(f32::is_finite);
        let cool = |reading: Option<f32>| reading.is_some_and(|temp| temp.is_finite() && temp < HOLD_COOL_C);
        if at_limit(&inputs) {
            self.hold_hot = true;
        } else if self.hold_hot && !self.hold_blind() && cool(inputs.cpu_package) && (!self.gpu_seen || cool(inputs.gpu_core)) {
            self.hold_hot = false;
        }
        if self.mode == Mode::Controlling {
            let identifying = self.identify.as_ref().map(|run| run.channel);
            let prior = self.last_raw;
            self.end_holds(now, description.headers, snapshot.as_ref());
            self.write_fans(now, description.headers, snapshot.as_ref(), None);
            self.check_stalls(now, description.headers, snapshot.as_ref(), identifying, &prior);
        } else {
            self.stalls = [StallWatch::default(); CHANNEL_COUNT];
        }
        let gpu_temp = inputs.gpu_core.filter(|t| (1.0..=110.0).contains(t));
        if let Some(t) = gpu_temp {
            self.gpu_hot = gpu_hot(self.gpu_hot, t);
        }
        let gpu_duty = match (&mut self.gpu_curve, gpu_temp) {
            (Some(curve), Some(_)) if self.mode == Mode::Controlling => {
                let cmd = curve.tick(elapsed.as_secs_f64(), &inputs).channels[0];
                // Never hold a low manual command through a hot reading or sensor loss.
                if self.gpu_hot { Some(100) } else { cmd.applied_duty.filter(|d| *d != 0) }
            }
            _ => None,
        };
        self.set_gpu(gpu_duty);
        self.fill_daemon_status(now, unix_ms, snapshot.as_ref());
        if missing_file && self.mode == Mode::Controlling && self.block.message().is_empty() {
            self.block.set_message("File sensor unavailable or stale. Dependent curves request full duty.");
        }
        if let Some(error) = &self.gpu_error
            && self.mode == Mode::Controlling && self.config_error.is_none()
            && self.failing.iter().all(Option::is_none) {
            self.block.set_message(error);
        }
        &self.block
    }

    fn write_fans(&mut self, now: Instant, headers: &[Header], snapshot: Option<&Snapshot>, only: Option<usize>) {
        let force = only.is_none() && std::mem::take(&mut self.force_write);
        if self.identify.as_ref().is_some_and(|run| now >= run.deadline) {
            self.identify = None;
        }
        for (channel, &header) in headers.iter().enumerate() {
            if only.is_some_and(|index| index != channel) { continue; }
            let command = self.commands[channel];
            let identifying = self.identify.as_ref().is_some_and(|run| run.channel == channel);
            if !command.controlled && !identifying {
                // Its profile was removed while taken: back to the BIOS.
                if self.is_taken(channel) {
                    self.release(channel, now);
                }
                continue;
            }
            let duty = match self.held[channel] {
                _ if identifying => Some(100),
                Some(Held::Full { .. }) => Some(100),
                // Identify ended between two control ticks, and nothing has checked the
                // temperatures since the last one: its full duty stays until the next.
                Some(Held::Hold { .. }) if only.is_some() => Some(100),
                Some(Held::Hold { duty, .. }) => Some(duty),
                None => command.applied_duty,
            };
            let Some(duty) = duty else { continue };
            let configured = self.config.channels.iter().find(|c| usize::from(c.index) == channel);
            let raw = duty_to_raw(header.configured(configured), duty);
            let restart = HOLD_RESTART.max(Duration::from_millis(configured.map_or(0, |c| c.start_duration_ms.into())));
            let manual = snapshot.and_then(|s| s.channels[channel].manual);
            let taken = self.is_taken(channel);
            if !taken || manual == Some(false) {
                self.stalls[channel].taken_at = None;
                self.stalls[channel].since = None;
            }
            let writing = needs_write(force, self.last_raw[channel], raw, taken, manual);
            if writing {
                if taken && manual == Some(false) && !force && self.last_raw[channel] == Some(raw) {
                    (self.log)(&format!("{} was back on BIOS control: taking it again", self.header_name(channel)));
                }
                let running = self.board.fan_control_running();
                if running != Some(false) {
                    self.yield_to_fan_control(now, running);
                    break;
                }
                // The firmware has it again: take a fresh save, keeping the old one until then.
                match self.write(channel, raw, manual == Some(false)) {
                    Ok(()) => {
                        self.stalls[channel].taken_at.get_or_insert(now);
                        self.recovered(channel);
                    }
                    Err(WriteFailure::FanControl(running)) => {
                        self.yield_to_fan_control(now, running);
                        break;
                    }
                    Err(WriteFailure::Hardware(error)) => {
                        self.channel_failed(now, channel, format!("writing {} failed: {error}", self.header_name(channel)));
                        // The fan has not had its restart: the time starts with a write that succeeds.
                        if let Some(Held::Full { wait, .. }) = &mut self.held[channel] { *wait = None; }
                        self.engine.restart(channel);
                        continue;
                    }
                }
            }
            if let Some(Held::Full { wait, .. }) = &mut self.held[channel] {
                wait.get_or_insert_with(|| {
                    let look = if writing { self.board.write_completed_at(now) } else { now } + restart;
                    (look, look + HOLD_RESTART_MORE)
                });
            }
            if let Some(run) = self.identify.as_mut().filter(|run| run.channel == channel && !run.spinning) {
                run.deadline = now + IDENTIFY_DURATION;
                run.spinning = true;
            }
        }
    }

    fn check_stalls(&mut self, now: Instant, headers: &[Header], snapshot: Option<&Snapshot>, identifying: Option<usize>, prior: &[Option<u8>; CHANNEL_COUNT]) {
        for (channel, header) in headers.iter().enumerate() {
            let configured = self.config.channels.iter().find(|c| usize::from(c.index) == channel);
            let watch = &mut self.stalls[channel];
            if !self.commands[channel].controlled || !header.has_tach || !configured.is_some_and(|c| c.tach) {
                *watch = StallWatch::default();
                continue;
            }
            // A successful stop ends the episode. Missing tach samples, failed writes
            // and low but nonzero commands cannot clear a latched stall.
            if self.last_raw[channel] == Some(0) {
                *watch = StallWatch { taken_at: watch.taken_at, started_at: watch.started_at, ..StallWatch::default() };
                self.alerts[channel] = None;
                continue;
            }
            // Exclude only the bounded spin-up interval from zero-RPM timing. A Start given again
            // to a fan that stands still does not put its alert off.
            let starting = self.engine.starting(channel, now.duration_since(self.started).as_secs_f64());
            if starting && !watch.stalled && !watch.starting {
                (watch.since, watch.still) = (None, None);
                continue;
            }
            let rpm = snapshot.map(|s| &s.channels[channel])
                .filter(|reading| reading.manual == Some(true)).and_then(|reading| reading.rpm);
            let Some(duty) = prior[channel].zip(self.last_raw[channel]).map(|(before, after)| before.min(after)) else {
                (watch.since, watch.still) = (None, None);
                continue;
            };
            // The curve takes a driven fan to turn. One that stands still, for whatever reason,
            // needs its Start again: this can only raise its duty.
            watch.starting &= rpm.is_none_or(|rpm| rpm == 0);
            // A Start waits while the curve asks for 0%: both times count from when it is given.
            if watch.starting && self.engine.start_due(channel) {
                (watch.started_at, watch.still) = (Some(now), None);
            }
            let still = rpm == Some(0) && duty > 0 && !starting && self.held[channel].is_none() && identifying != Some(channel);
            if watch.wants_start(now, still) && self.engine.start_again(channel) {
                let before = watch.started_at.replace(now);
                (watch.still, watch.starting) = (None, true);
                if before.is_none_or(|at| now.duration_since(at) >= START_AGAIN_LOGGED) {
                    (self.log)(&format!("{} reads 0 RPM although it is driven: starting the fan again", header.name));
                }
            }
            // A header may gain tach monitoring while already under control.
            watch.taken_at.get_or_insert(now);
            let pump = header.configured(configured).role == HeaderRole::Pump;
            // A hold below full duty may stop a fan on purpose, to find where it stops. It never
            // stops a pump, and at full duty every fan turns: those stay watched, as a cooling
            // map holds every header for an hour or more.
            let testing = self.held[channel].is_some() && !pump && self.last_raw[channel] != Some(255);
            if watch.observe(now, rpm, duty, identifying == Some(channel) || testing) {
                let alert = StallAlert {
                    pump,
                    fan: configured.unwrap().name.clone(),
                };
                (self.log)(&format!("{}: {} ({})", alert.title(), alert.fan, header.name));
                self.alerts[channel] = Some(alert);
            }
        }
    }

    pub fn take_stall_alerts(&mut self) -> [Option<StallAlert>; CHANNEL_COUNT] {
        std::mem::take(&mut self.alerts)
    }

    fn write(&mut self, channel: usize, raw: u8, resave: bool) -> Result<(), WriteFailure> {
        match self.board.write(channel, raw, &mut self.saved[channel], resave) {
            Ok(()) => {
                self.last_raw[channel] = Some(raw);
                Ok(())
            }
            Err(refused @ WriteFailure::FanControl(_)) => Err(refused),
            Err(WriteFailure::Hardware(error)) => {
                self.last_raw[channel] = None;
                if let Some(saved) = self.saved[channel].as_ref() {
                    if let Err(rollback) = self.board.restore(channel, saved, RESTORE_WAIT) {
                        self.unverified[channel] = true;
                        return Err(WriteFailure::Hardware(format!("{error}; rollback failed: {rollback}")));
                    }
                    self.saved[channel] = None;
                    self.stalls[channel] = StallWatch::default();
                }
                Err(WriteFailure::Hardware(error))
            }
        }
    }

    /// Gives one taken header back; on failure it stays taken, and is retried (every
    /// [`RELEASE_RETRY`] while not controlling, at the next write's release, and at exit).
    fn release(&mut self, channel: usize, now: Instant) -> bool {
        self.release_waiting(channel, now, RESTORE_WAIT)
    }

    fn release_waiting(&mut self, channel: usize, now: Instant, wait: Duration) -> bool {
        let Some(saved) = self.saved[channel].as_ref() else { return true };
        self.last_raw[channel] = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.board.restore(channel, saved, wait)))
            .unwrap_or_else(|_| Err("restore panicked".into()));
        match result {
            Ok(()) => {
                self.saved[channel] = None;
                self.stalls[channel] = StallWatch::default();
                (self.log)(&format!("{}: verified automatic control", self.header_name(channel)));
                self.recovered(channel);
                true
            }
            Err(error) => {
                self.unverified[channel] = true;
                self.channel_failed(now, channel, format!("giving {} back to the BIOS failed: {error}", self.header_name(channel)));
                // It stays manual at the duty of a hold, chosen without regard to the temperatures,
                // and nothing watches that any more: full duty until the hand-back works. Not while
                // Fan Control may drive it, which the write checks again, and not on the way to
                // sleep, where every hand-back shares one deadline.
                if self.cut_short[channel].is_some() && !self.suspended && self.board.fan_control_running() == Some(false) {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.board.write(channel, 255, &mut self.saved[channel], false)
                    }));
                }
                false
            }
        }
    }

    /// Before suspend: CPU and pump headers first, then the rest, all sharing one deadline, and
    /// failed ones retried until it passes. Headers that remain keep their save and durable
    /// record through sleep and wake. Returns how many remain.
    fn release_before(&mut self, now: Instant, deadline: Instant) -> usize {
        self.identify = None;
        self.drop_holds();
        let headers = self.description.map_or(&[][..], |board| board.headers);
        let mut order: Vec<usize> = (0..CHANNEL_COUNT).collect();
        order.sort_by_key(|&channel| match headers.get(channel).map(|header| header.role) {
            Some(HeaderRole::Cpu | HeaderRole::Pump | HeaderRole::FanOrPump) => 0,
            _ => 1,
        });
        loop {
            let mut remaining = 0;
            for &channel in &order {
                if !self.is_taken(channel) {
                    continue;
                }
                let wait = deadline.saturating_duration_since(Instant::now()).min(RESTORE_WAIT);
                if wait.is_zero() || !self.release_waiting(channel, now, wait) {
                    remaining += 1;
                }
            }
            remaining += usize::from(!self.set_gpu(None));
            if remaining == 0 || Instant::now() + Duration::from_millis(50) >= deadline {
                return remaining;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn set_gpu(&mut self, duty: Option<u8>) -> bool {
        if self.description.is_none() { return true; }
        if !self.gpu_checked {
            match self.board.recover_gpu() {
                Ok(recovered) => {
                    self.gpu_checked = true;
                    self.gpu_pending = false;
                    self.gpu_error = None;
                    if let Some(mask) = recovered {
                        (self.log)(&format!("NVIDIA startup recovery: automatic policy confirmed for fan mask {mask:#x}"));
                        return true;
                    }
                }
                Err(e) => {
                    self.gpu_pending = true;
                    let error = format!("NVIDIA recovery pending: {e}");
                    if self.gpu_error.as_ref() != Some(&error) {
                        (self.log)(&error);
                        self.gpu_error = Some(error);
                    }
                    return false;
                }
            }
        }
        if !self.gpu_pending && duty.is_none() {
            self.gpu_error = None;
            return true;
        }
        let wanted = duty.is_some();
        // Never resume manual writes while a previous restore is unconfirmed.
        let duty = duty.filter(|_| !self.gpu_blocked);
        self.gpu_pending = true;
        self.gpu_blocked = true; // until this command is confirmed
        match self.board.gpu_fans(duty) {
            Ok(()) => {
                self.gpu_pending = duty.is_some();
                self.gpu_blocked = false;
                if duty.is_some() || !wanted {
                    self.gpu_error = None;
                }
                true
            }
            Err(e) => {
                let error = format!("NVIDIA fan control: {e}");
                if self.gpu_error.as_ref() != Some(&error) {
                    (self.log)(&error);
                    self.gpu_error = Some(error);
                }
                false
            }
        }
    }

    /// Gives every taken header back; returns how many failed.
    pub fn release_all(&mut self, now: Instant) -> usize {
        self.release_headers(now) + usize::from(!self.set_gpu(None))
    }

    fn release_headers(&mut self, now: Instant) -> usize {
        self.identify = None;
        self.drop_holds();
        (0..CHANNEL_COUNT).filter(|&channel| !self.release(channel, now)).count()
    }

    /// A write or restore failed: shown in the status for a while; logged only when the header
    /// starts failing or fails differently, so a stuck header does not fill the log.
    fn channel_failed(&mut self, now: Instant, channel: usize, text: String) {
        if self.failing[channel].as_deref() != Some(text.as_str()) {
            (self.log)(&text);
            self.failing[channel] = Some(text.clone());
        }
        self.last_error = Some((text, now));
    }

    fn recovered(&mut self, channel: usize) {
        if self.failing[channel].take().is_some() {
            (self.log)(&format!("{} works again", self.header_name(channel)));
        }
    }

    /// Something outside the engine to show in the status for a while (e.g. the window's
    /// program is missing). Not logged here.
    pub fn report(&mut self, now: Instant, text: String) {
        self.last_error = Some((text, now));
    }

    // Allow a retiring job to exit and its replacement to initialize. Always
    // give the motherboard its two attempts before waiting for the GPU.
    fn finish_gpu(&mut self) -> bool {
        let deadline = Instant::now() + SUSPEND_BUDGET;
        while !self.set_gpu(None) {
            let pause = Duration::from_millis(50);
            if Instant::now() + pause >= deadline { return false; }
            std::thread::sleep(pause);
        }
        true
    }

    /// The last thing before exit: every fan back to the BIOS, the state `Stopped`.
    pub fn shutdown(&mut self, why: &str) -> &StatusBlock {
        let now = Instant::now();
        let mut failures = self.release_headers(now);
        if failures > 0 {
            // One more try each: a busy bus is the usual cause.
            failures = self.release_headers(now);
        }
        if self.recovery != Recovery::Clear && self.description.is_some() {
            self.reconcile(now);
        }
        let unresolved = match &self.recovery { Recovery::Needed { headers, .. } => *headers, _ => 0 };
        failures += usize::from(!self.finish_gpu());
        failures += unresolved.count_ones() as usize;
        self.mode = Mode::Paused(Pause::User);
        self.block.state = EngineState::Stopped as u32;
        if self.gpu_pending {
            let text = format!("{why}; NVIDIA automatic control unconfirmed. Restart the computer. Total hand-back failures: {failures}");
            self.block.set_message(&text);
            (self.log)(&text);
        } else if let Recovery::Waiting(deferred) = &self.recovery {
            let text = format!("{why}; headers recorded by an earlier process were not checked ({deferred}): run `fanctl-poc release all` with Fan Control closed");
            self.block.set_message(&text);
            (self.log)(&text);
        } else if failures == 0 {
            self.block.set_message(&format!("{why}; all headers taken by this engine were released to the BIOS"));
            (self.log)(&format!("stopped ({why}); all headers taken by this engine were released to the BIOS"));
        } else {
            let text = format!("{why}; {failures} fan(s) could not be given back to the BIOS: run `fanctl-poc release all` or restart");
            self.block.set_message(&text);
            (self.log)(&text);
        }
        for (channel, status) in self.block.channels.iter_mut().enumerate() {
            status.applied_duty = f32::NAN;
            status.identify = 0;
            status.stalled = 0;
            status.manual = if unresolved & (1 << channel) != 0 { 2 } else { u8::from(self.saved[channel].is_some()) };
        }
        &self.block
    }

    /// [`Daemon::shutdown`], with one more hand-back if it panics. The panic is logged (and by
    /// the process's panic hook), then every header still in the durable record gets
    /// [`Daemon::hand_back_after_panic`]. The caller decides the exit code from the outcome.
    pub fn stop(&mut self, why: &str) -> (StopOutcome, StatusBlock) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| *self.shutdown(why))) {
            Ok(block) => (StopOutcome::Clean, block),
            Err(_) => {
                (self.log)(&format!("the hand-back at exit panicked ({why}); retrying every header in the recovery record"));
                let outcome = if self.hand_back_after_panic(why) { StopOutcome::PanicRecovered } else { StopOutcome::PanicUnconfirmed };
                (outcome, self.block)
            }
        }
    }

    /// The single retry after `shutdown` panicked. Its bookkeeping is not trusted: the durable
    /// record decides what is handed back, through the startup hand-back path (release to
    /// automatic mode, confirm by readback, and only then clear the record bit). Returns
    /// whether every recorded header and every header this engine saved is confirmed on BIOS
    /// control. A deferred check (bus busy, Fan Control running) or a panic counts as unconfirmed.
    fn hand_back_after_panic(&mut self, why: &str) -> bool {
        let result = if self.description.is_some() {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.board.reconcile_recorded()))
                .unwrap_or_else(|_| Err(ReconcileError::Failed("the retry panicked".into())))
        } else {
            Ok(Vec::new()) // No board description: nothing was taken or checked at start.
        };
        let mut unconfirmed = 0u32;
        let mut failure = None;
        match result {
            Ok(outcomes) => {
                for (index, outcome) in outcomes {
                    match outcome {
                        Ok(()) => {
                            if let Some(slot) = self.saved.get_mut(index) {
                                *slot = None;
                            }
                            (self.log)(&format!("{}: verified automatic control by the retry", self.header_label(index)));
                        }
                        Err(error) => {
                            unconfirmed |= 1u32.checked_shl(index as u32).unwrap_or(0);
                            failure.get_or_insert(format!("{}: {error}", self.header_label(index)));
                        }
                    }
                }
            }
            Err(ReconcileError::Deferred(error) | ReconcileError::Failed(error)) => {
                // The record was not read: no header can be shown as on BIOS control.
                let count = self.description.map_or(0, |board| board.headers.len());
                unconfirmed = (0..count).fold(0, |mask, index| mask | (1 << index));
                failure = Some(error);
            }
        }
        // A header this engine saved but the record did not list was not retried.
        for channel in (0..CHANNEL_COUNT).filter(|&channel| self.saved[channel].is_some()) {
            unconfirmed |= 1 << channel;
            failure.get_or_insert_with(|| format!("{}: not in the recovery record", self.header_name(channel)));
        }
        self.mode = Mode::Paused(Pause::User);
        self.block.state = EngineState::Stopped as u32;
        // A panic handing back the motherboard can precede the first GPU release.
        let gpu_ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.finish_gpu())).unwrap_or(false);
        let confirmed = failure.is_none() && gpu_ok;
        let text = match failure {
            _ if !gpu_ok => format!("{why}; NVIDIA automatic control unconfirmed after retry. Restart Windows. Unconfirmed motherboard mask: {unconfirmed:#x}"),
            None => format!("{why}; the hand-back panicked, and a retry confirmed every recorded header on BIOS control"),
            Some(error) => format!("{why}; the hand-back panicked and its retry failed ({error}): run `fanctl-poc release all` as administrator"),
        };
        self.block.set_message(&text);
        (self.log)(&text);
        for (channel, status) in self.block.channels.iter_mut().enumerate() {
            status.applied_duty = f32::NAN;
            status.identify = 0;
            status.stalled = 0;
            status.manual = if unconfirmed & (1 << channel) != 0 { 2 } else { 0 };
        }
        confirmed
    }

    fn fill_daemon_status(&mut self, now: Instant, unix_ms: u64, snapshot: Option<&Snapshot>) {
        self.block.tick = self.ticks;
        self.block.unix_ms = unix_ms;
        self.block.config_mtime = self.config_mtime;
        let recent_error = self.failing.iter().find_map(Option::as_deref).or_else(|| self
            .last_error
            .as_ref()
            .filter(|(_, at)| now.duration_since(*at) < ERROR_SHOWN_FOR)
            .map(|(text, _)| text.as_str()));
        let description = self.description;
        let unresolved = match &self.recovery { Recovery::Needed { headers, .. } => *headers, _ => 0 };
        let recovery = self.recovery_text(&self.recovery);
        let bios = bios_text(description.map_or(&[][..], |board| board.headers), snapshot);
        let block = &mut self.block;
        let (state, message): (EngineState, String) = match self.mode {
            Mode::Unsupported => return,
            _ if unresolved != 0 => (EngineState::Failed, recovery),
            Mode::AwaitingConfig => (EngineState::Failed, format!("Configuration unavailable. mdfan controls no fan; {} {}",
                bios, self.config_error.as_deref().unwrap_or("Waiting for a valid configuration."))),
            Mode::Starting => (EngineState::Starting, match &self.recovery {
                Recovery::Waiting(why) => format!("Checking headers recorded by an earlier process: {why}. No manual writes until then.{}",
                    if self.gpu_pending { " NVIDIA automatic control unconfirmed; retrying." } else { "" }),
                _ => "Waiting for the first control tick".into(),
            }),
            Mode::Controlling => match (&self.config_error, recent_error) {
                // A write or hand-back failure is more urgent than a refused file: show both.
                (Some(config), Some(error)) => (EngineState::Running, format!("{error}. The configuration was also refused: {config}")),
                (Some(error), None) => (EngineState::ConfigError, error.clone()),
                (None, Some(error)) => (EngineState::Running, error.to_string()),
                (None, None) => (EngineState::Running, String::new()),
            },
            Mode::Paused(_) if self.saved.iter().any(Option::is_some) => {
                let stuck: Vec<&str> =
                    (0..CHANNEL_COUNT).filter(|&channel| self.saved[channel].is_some()).filter_map(|channel| description.and_then(|board| board.headers.get(channel))).map(|header| header.name).collect();
                let why = (0..CHANNEL_COUNT).find_map(|channel| self.failing[channel].as_deref()).unwrap_or("unknown error");
                (EngineState::Paused, format!("{} could not be given back to the BIOS yet ({why}); retrying", stuck.join(", ")))
            }
            Mode::Paused(_) if self.gpu_pending => (EngineState::Paused,
                format!("Paused: NVIDIA automatic control unconfirmed; retrying. {bios}")),
            Mode::Paused(Pause::User) => (EngineState::Paused, format!("Paused: mdfan controls no fan until you resume; {bios}")),
            Mode::Paused(Pause::ScanFailed) => (EngineState::Paused, "Process enumeration failed. Waiting to verify Fan Control has exited.".into()),
            Mode::Paused(Pause::FanControl) => {
                (EngineState::Paused, "Fan Control is running: mdfan leaves the fans to it until it exits".into())
            }
        };
        block.state = state as u32;
        block.set_message(&message);
        let controlling = self.mode == Mode::Controlling;
        for (channel, status) in block.channels.iter_mut().enumerate() {
            status.stalled = u8::from(controlling && self.stalls[channel].stalled);
            status.rpm_valid = 0;
            status.manual = 2; // mode unavailable in the current snapshot
            if let Some(snapshot) = snapshot {
                let reading = snapshot.channels[channel];
                status.rpm = reading.rpm.unwrap_or(0);
                status.rpm_valid = u8::from(reading.rpm.is_some());
                if let Some(pwm) = reading.pwm_out {
                    status.pwm_raw = pwm;
                }
                if let Some(manual) = reading.manual {
                    status.manual = u8::from(manual);
                }
            }
            if self.unverified[channel] {
                // The sample predates a failed transaction: neither its mode nor its PWM holds.
                status.manual = 2;
                status.pwm_raw = 0;
            }
            if unresolved & (1 << channel) != 0 && status.manual == 0 {
                // Never BIOS control for a header whose hand-back is unconfirmed.
                status.manual = 2;
            }
            status.applied_duty = self.last_raw[channel].filter(|_| controlling)
                .map_or(f32::NAN, |raw| (f32::from(raw) * 100.0 / 255.0).round());
            status.identify = self.identify.as_ref().filter(|run| run.channel == channel && run.spinning).map_or(0, |run| {
                let left = run.deadline.saturating_duration_since(now).as_secs_f32().ceil();
                left.clamp(0.0, f32::from(IDENTIFY_SECONDS)) as u8
            }) | match self.held[channel].filter(|_| controlling) {
                Some(Held::Hold { .. }) => HELD,
                Some(Held::Full { .. }) => AFTER_HOLD,
                None => 0,
            };
        }
    }

    pub fn swap_tray_samples(&mut self, other: &mut Vec<crate::tray::numbers::Sample>) {
        // Only replace the status tooltip when it would show ordinary temperatures.
        if self.mode == Mode::Controlling && self.recovery == Recovery::Clear && self.config_error.is_none() && self.gpu_error.is_none() && !self.suspended {
            std::mem::swap(&mut self.tray_samples, other);
        } else {
            other.clear();
        }
    }

    /// The tray icon's tooltip.
    pub fn tray_text(&self) -> String {
        let temp = |value: f32| if value.is_finite() { format!("{value:.0} °C") } else { "—".into() };
        if matches!(self.recovery, Recovery::Needed { .. }) {
            return "mdfan · header recovery needed, see the window".into();
        }
        if self.gpu_error.is_some() {
            return "mdfan · NVIDIA fan control error, check the engine log".into();
        }
        match (self.mode, &self.config_error) {
            (Mode::AwaitingConfig, _) => "mdfan · configuration unavailable, BIOS control".into(),
            (Mode::Unsupported, _) => "mdfan · unsupported board".into(),
            (Mode::Starting, _) => "mdfan · starting".into(),
            (Mode::Paused(_), _) if self.saved.iter().any(Option::is_some) => "mdfan · paused, hand-back unconfirmed".into(),
            (Mode::Paused(Pause::User), _) => "mdfan · paused, fans on BIOS control".into(),
            (Mode::Paused(Pause::ScanFailed), _) => "mdfan · process scan failed".into(),
            (Mode::Paused(Pause::FanControl), _) => "mdfan · Fan Control is running".into(),
            (Mode::Controlling, Some(_)) => "mdfan · config error, see the window".into(),
            (Mode::Controlling, None) => format!(
                "mdfan · CPU {} · GPU {}",
                temp(self.block.cpu_package),
                temp(self.block.gpu_core)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    enum Op {
        Take(usize),
        Write(usize, u8),
        Restore(usize, u8),
        /// A recorded header handed back at startup, without saved state.
        Release(usize),
    }

    #[derive(Default)]
    struct Fake {
        calls: Calls,
        process_list: Option<crate::procs::ProcessList>,
        cpu: Option<f32>,
        gpu: Option<f32>,
        gpu_recovery: Option<Result<Option<u32>, String>>,
        gpu_commands: Vec<Option<u8>>,
        check_release_order: bool,
        gpu_offline: bool,
        /// Every duty is refused for this reason; hand-backs still work.
        gpu_refuses: Option<&'static str>,
        gpu_waits: u32,
        fan_control: bool,
        scan_fails_after: Option<u32>,
        busy: bool,
        fail_writes: bool,
        fail_restores: bool,
        panic_restoring: Option<usize>,
        manual: u16,
        firmware_command: Option<u8>,
        stopped: u16,
        ops: Vec<Op>,
        /// The durable pending mask, shared with earlier processes.
        recorded: u32,
        /// Recorded headers whose release cannot be confirmed.
        reconcile_fails: u32,
        records_unreadable: bool,
        /// A write fails before saving anything (a bus lock timeout).
        write_busy: bool,
        /// Simulated time spent in writes since the start of the tick under test.
        write_elapsed: Duration,
        /// One earlier write delays this tick and fails.
        slow_failed_write: Option<usize>,
        /// Fan Control starts while the write waits for the bus.
        fan_control_starts_on_lock: bool,
        /// Every restore waits its full bus timeout, then fails.
        restore_bus_busy: bool,
        restore_waits: Vec<(usize, Duration)>,
        /// The next this many restores fail.
        failing_restores: u32,
        /// Reconciliation cannot get the bus lock.
        reconcile_bus_busy: bool,
        /// Reconciliation panics.
        panic_reconciling: bool,
    }

    /// Board calls during the measured interval. Driver costs below assume an idle EC,
    /// a healthy Intel/NVIDIA pair and no errors, retries or ownership changes.
    #[derive(Default)]
    struct Calls {
        cpu: u32,
        gpu: u32,
        snapshots: u32,
        process_checks: u32,
    }

    impl Board for Fake {
        type Saved = u8;
        fn cpu_temp(&mut self) -> Option<f32> {
            self.calls.cpu += 1;
            self.cpu
        }
        fn gpu_temp(&mut self, _now: Instant) -> Option<f32> {
            self.calls.gpu += 1;
            self.gpu
        }
        fn recover_gpu(&mut self) -> Result<Option<u32>, String> {
            self.gpu_recovery.take().unwrap_or(Ok(None))
        }
        fn gpu_fans(&mut self, duty: Option<u8>) -> Result<(), String> {
            if duty.is_none() && self.check_release_order {
                assert_eq!(self.manual, 0, "release the motherboard before waiting on a GPU helper");
            }
            self.gpu_commands.push(duty);
            if let Some(why) = self.gpu_refuses.filter(|_| duty.is_some()) { return Err(why.into()); }
            if duty.is_none() && self.gpu_waits > 0 {
                self.gpu_waits -= 1;
                return Err("waiting for the GPU worker".into());
            }
            if self.gpu_offline { return Err("worker disconnected".into()); }
            Ok(())
        }
        fn snapshot(&mut self) -> Option<Snapshot> {
            self.calls.snapshots += 1;
            (!self.busy).then(|| Snapshot {
                channels: std::array::from_fn(|index| fanctl_hw::chip::ChannelReading {
                    rpm: Some(if self.stopped & (1 << index) == 0 { 900 } else { 0 }),
                    pwm_out: Some(80), manual: Some((self.manual >> index) & 1 != 0),
                }),
                error: None,
                board_temps: [Some(37), Some(43), Some(39)],
            })
        }
        fn write(&mut self, channel: usize, raw: u8, saved: &mut Option<u8>, resave: bool) -> Result<(), WriteFailure> {
            if self.slow_failed_write == Some(channel) {
                self.write_elapsed += Duration::from_secs(3);
                return Err("the bus is busy".to_string().into());
            }
            if self.write_busy {
                return Err("the bus is busy".to_string().into());
            }
            if self.fan_control_starts_on_lock {
                self.fan_control = true;
                return Err(WriteFailure::FanControl(Some(true)));
            }
            if saved.is_none() || resave {
                self.recorded |= 1 << channel;
                self.ops.push(Op::Take(channel));
                *saved = Some(self.firmware_command.unwrap_or(128 + channel as u8));
            }
            self.manual |= 1 << channel;
            if self.fail_writes {
                return Err("command failed after setting manual mode".to_string().into());
            }
            self.ops.push(Op::Write(channel, raw));
            Ok(())
        }
        fn write_completed_at(&self, tick: Instant) -> Instant {
            tick + self.write_elapsed
        }
        fn restore(&mut self, channel: usize, saved: &Self::Saved, wait: Duration) -> Result<(), String> {
            assert_ne!(self.panic_restoring, Some(channel), "injected restore panic");
            self.restore_waits.push((channel, wait));
            if self.restore_bus_busy {
                std::thread::sleep(wait);
                return Err("the bus is busy".into());
            }
            if self.fail_restores {
                return Err("bus busy".into());
            }
            if self.failing_restores > 0 {
                self.failing_restores -= 1;
                return Err("bus busy".into());
            }
            self.manual &= !(1 << channel);
            self.recorded &= !(1 << channel);
            self.ops.push(Op::Restore(channel, *saved));
            Ok(())
        }
        fn reconcile_recorded(&mut self) -> Result<Reconciled, ReconcileError> {
            assert!(!self.panic_reconciling, "injected reconcile panic");
            if self.reconcile_bus_busy {
                return Err(ReconcileError::Deferred("the bus is busy".into()));
            }
            if self.records_unreadable {
                return Err(ReconcileError::Failed("reading recovery records: access denied".into()));
            }
            let recorded = self.recorded;
            if recorded != 0 {
                match self.fan_control_running() {
                    Some(false) => {}
                    Some(true) => return Err(ReconcileError::Deferred("Fan Control is running".into())),
                    None => return Err(ReconcileError::Deferred("the process scan was incomplete".into())),
                }
            }
            Ok((0..32).filter(|index| recorded & (1 << index) != 0).map(|index| {
                if self.reconcile_fails & (1 << index) != 0 {
                    return (index, Err("could not read header control mode".to_string()));
                }
                self.manual &= !(1 << index);
                self.recorded &= !(1 << index);
                self.ops.push(Op::Release(index));
                (index, Ok(()))
            }).collect())
        }
        fn fan_control_running(&mut self) -> Option<bool> {
            self.calls.process_checks += 1;
            if let Some(list) = self.process_list.as_mut() {
                return list.is_running("AbsentTest.exe");
            }
            if self.scan_fails_after.is_some_and(|limit| self.calls.process_checks > limit) { return None; }
            Some(self.fan_control)
        }
    }

    thread_local! {
        static LOGGED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Collects the log lines of this test's thread.
    fn quiet(line: &str) {
        LOGGED.with_borrow_mut(|lines| lines.push(line.to_string()));
    }

    fn logged(containing: &str) -> usize {
        LOGGED.with_borrow(|lines| lines.iter().filter(|line| line.contains(containing)).count())
    }

    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    struct Run {
        daemon: Daemon<Fake>,
        t0: Instant,
        secs: u64,
    }

    impl Run {
        fn new(fake: Fake) -> Self {
            Self::with_config(Config::example(), fake)
        }
        fn with_config(config: Config, fake: Fake) -> Self {
            Self::with_identity(config, fake, BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product))
        }
        fn with_identity(config: Config, fake: Fake, identity: BoardIdentity) -> Self {
            let t0 = Instant::now();
            Run { daemon: Daemon::new(fake, &identity, config, 0, None, t0, quiet), t0, secs: 0 }
        }
        fn now(&self) -> Instant {
            self.t0 + Duration::from_secs(self.secs)
        }
        fn tick(&mut self) -> StatusBlock {
            self.secs += 1;
            let now = self.now();
            *self.daemon.tick(now, 0, None)
        }
        fn ticks(&mut self, n: usize) {
            for _ in 0..n {
                self.tick();
            }
        }
        fn ops(&mut self) -> Vec<Op> {
            std::mem::take(&mut self.daemon.board.ops)
        }
        fn board(&mut self) -> &mut Fake {
            &mut self.daemon.board
        }
    }

    #[test]
    fn shutdown_waits_for_worker_reconnection_after_releasing_headers() {
        let mut run = Run::new(warm());
        run.tick();
        assert!(run.daemon.set_gpu(Some(60)));
        run.board().check_release_order = true;
        run.board().gpu_waits = 5;
        let status = *run.daemon.shutdown("test");
        assert!(!run.daemon.gpu_pending, "{}", status.message());
        assert_eq!(run.board().gpu_commands.len(), 7);
        assert_eq!(run.board().manual, 0);
    }

    #[test]
    fn gpu_recovery_precedes_manual_commands_even_with_no_profile() {
        let mut run = Run::new(warm());
        run.board().gpu_recovery = Some(Err("card absent".into()));
        run.tick();
        assert!(run.daemon.gpu_pending);
        assert!(run.daemon.tray_text().contains("NVIDIA"));
        run.daemon.tray_samples.push(Default::default());
        let mut icons = vec![];
        run.daemon.swap_tray_samples(&mut icons);
        assert!(icons.is_empty(), "recovery failure must remain visible");
        run.board().gpu_recovery = Some(Ok(Some(3)));
        assert!(run.daemon.set_gpu(Some(60)));
        assert!(run.board().gpu_commands.is_empty());
        assert!(!run.daemon.gpu_pending);
        assert!(run.daemon.set_gpu(Some(60)));
        assert_eq!(run.board().gpu_commands, [Some(60)]);
    }

    /// A GPU curve that is off at 45 °C, 60% at 65 °C and 100% from 80 °C; not yet assigned.
    fn graphics_config() -> Config {
        let mut cfg = Config::generic();
        let mut gpu = cfg.profiles[0].clone();
        gpu.name = "Graphics".into();
        gpu.sensor = "gpu_core".into();
        gpu.function = Default::default();
        gpu.speed_profile = vec![(45.0, 0), (65.0, 60), (80.0, 100)];
        cfg.profiles.push(gpu);
        cfg
    }

    /// Control with the graphics curve assigned, already at 76 °C and full duty.
    fn hot_gpu() -> (Run, Config) {
        let mut cfg = graphics_config();
        cfg.nvidia_profile = Some("Graphics".into());
        cfg.validate().unwrap();
        let mut run = Run::with_config(cfg.clone(), warm());
        assert_eq!(gpu_duty_at(&mut run, 74.0), Some(84), "the curve decides on the way up");
        assert_eq!(gpu_duty_at(&mut run, 76.0), Some(100));
        (run, cfg)
    }

    /// Ticks once at this GPU temperature and returns the duty commanded last.
    fn gpu_duty_at(run: &mut Run, temp: impl Into<Option<f32>>) -> Option<u8> {
        run.board().gpu = temp.into();
        run.tick();
        *run.board().gpu_commands.last().unwrap()
    }

    #[test]
    fn a_gpu_settling_around_75_degrees_holds_full_duty_until_70() {
        let (mut run, _) = hot_gpu();
        for temp in [74.0, 75.0, 74.0, 73.0, 75.0, 71.0, 70.5] {
            assert_eq!(gpu_duty_at(&mut run, temp), Some(100), "{temp} °C");
        }
        assert_eq!(gpu_duty_at(&mut run, 70.0), Some(73), "the curve again");
        assert_eq!(gpu_duty_at(&mut run, 74.0), Some(84), "released until 75 °C again");
        assert_eq!(gpu_duty_at(&mut run, 75.0), Some(100));
        assert_eq!(gpu_duty_at(&mut run, 45.0), None, "0% is still the card's own Fan Stop");
    }

    const REFUSED: &str = "unexpected NVIDIA fan control policy";

    /// Control with the graphics curve assigned at 65 °C, every duty refused for three ticks.
    fn refused_gpu() -> Run {
        let mut cfg = graphics_config();
        cfg.nvidia_profile = Some("Graphics".into());
        let mut run = Run::with_config(cfg, Fake { gpu: Some(65.0), gpu_refuses: Some(REFUSED), ..warm() });
        run.ticks(3);
        run
    }

    fn shows_gpu_error(run: &mut Run) -> bool {
        let shown = run.tick().message().contains("NVIDIA");
        assert_eq!(run.daemon.tray_text().contains("NVIDIA"), shown, "the tray and the window agree");
        shown
    }

    #[test]
    fn a_refused_gpu_command_stays_visible_and_is_logged_once() {
        let mut run = refused_gpu();
        for n in 1..=12 {
            assert!(shows_gpu_error(&mut run), "tick {n}");
        }
        assert_eq!(logged("NVIDIA fan control"), 1);
        assert!(run.board().gpu_commands.contains(&Some(60)), "still tried");
        assert!(run.board().gpu_commands.windows(2).all(|pair| pair[0].is_none() || pair[1].is_none()), "a hand-back between two attempts");
        run.board().gpu_refuses = Some("fan set changed");
        run.ticks(12);
        assert!(run.tick().message().contains("fan set changed"));
        assert_eq!(logged("NVIDIA fan control"), 2, "the new reason, once");
        // A duty that succeeds clears it.
        run.board().gpu_refuses = None;
        run.ticks(2);
        assert_eq!(run.board().gpu_commands.last(), Some(&Some(60)));
        assert!(!shows_gpu_error(&mut run));
    }

    #[test]
    fn a_gpu_error_does_not_outlive_the_wish_for_a_duty() {
        type Step = fn(&mut Run);
        let ends: [(&str, Step); 5] = [
            ("0% on the curve", |run| run.board().gpu = Some(45.0)),
            ("missing reading", |run| run.board().gpu = None),
            ("curve unassigned", |run| run.daemon.apply_config(Ok((graphics_config(), 1, Name::default())))),
            ("pause", |run| run.daemon.request(Request::Pause, run.now())),
            ("Fan Control", |run| run.board().fan_control = true),
        ];
        for (label, end) in ends {
            // After a failed duty, and after the hand-back that follows it.
            for extra in 0..2 {
                let mut run = refused_gpu();
                run.ticks(extra);
                assert!(run.daemon.gpu_error.is_some(), "{label}, {extra}: shown before");
                end(&mut run);
                run.tick(); // the hand-back, where one is still due
                assert!(!shows_gpu_error(&mut run), "{label}, {extra}");
                assert_eq!(run.board().gpu_commands.last(), Some(&None), "{label}, {extra}");
                assert!(!run.daemon.gpu_pending && run.daemon.gpu_error.is_none(), "{label}, {extra}");
            }
        }
    }

    #[test]
    fn a_gpu_worker_restart_clears_its_error_after_a_confirmed_hand_back() {
        let mut cfg = graphics_config();
        cfg.nvidia_profile = Some("Graphics".into());
        let mut run = Run::with_config(cfg, Fake { gpu: Some(65.0), ..warm() });
        run.ticks(2);
        run.board().gpu = None;
        run.board().gpu_offline = true;
        run.ticks(3);
        assert!(shows_gpu_error(&mut run));
        assert!(run.daemon.gpu_pending, "the hand-back is unconfirmed");
        // Readings are back before the hand-back is confirmed: still only hand-backs.
        run.board().gpu = Some(65.0);
        run.board().gpu_commands.clear();
        run.ticks(2);
        assert_eq!(run.board().gpu_commands, [None, None]);
        run.board().gpu_offline = false;
        assert!(shows_gpu_error(&mut run), "until a duty succeeds");
        assert!(!shows_gpu_error(&mut run));
        assert_eq!(run.board().gpu_commands, [None, None, None, Some(60)]);
        assert_eq!(logged("NVIDIA fan control"), 1);
    }

    #[test]
    fn a_reload_hands_back_the_gpu_only_when_its_curve_is_unassigned() {
        let (mut run, mut cfg) = hot_gpu();
        run.board().gpu_commands.clear();
        cfg.channels[0].name = "Renamed".into();
        run.daemon.apply_config(Ok((cfg, 1, Name::default())));
        run.tick();
        assert_eq!(run.board().gpu_commands, [Some(100)]);
        run.daemon.apply_config(Ok((graphics_config(), 2, Name::default())));
        assert_eq!(run.board().gpu_commands, [Some(100), None], "at once, not at the next tick");
        assert!(!run.daemon.gpu_pending);
    }

    #[test]
    fn a_reload_leaves_an_unconfirmed_gpu_hand_back_to_the_next_tick() {
        type Step = fn(&mut Run);
        let states: [(&str, Step); 4] = [
            ("controlling", |_| ()),
            ("paused", |run| run.daemon.request(Request::Pause, run.now())),
            ("Fan Control", |run| { run.board().fan_control = true; run.tick(); }),
            ("suspended", |run| run.daemon.request(Request::Suspending, run.now())),
        ];
        for (label, enter) in states {
            let (mut run, cfg) = hot_gpu();
            run.board().gpu_offline = true;
            run.tick();
            enter(&mut run);
            assert!(run.daemon.gpu_pending && run.daemon.gpu_error.is_some(), "{label}");
            run.board().gpu_commands.clear();
            run.daemon.apply_config(Ok((cfg, 1, Name::default())));
            assert!(run.board().gpu_commands.is_empty(), "{label}");
            assert!(run.daemon.gpu_pending && run.daemon.gpu_error.is_some(), "{label}: still owed");
            run.tick();
            assert_eq!(run.board().gpu_commands, [None], "{label}: retried");
            run.board().gpu_offline = false;
            run.tick();
            assert_eq!(run.board().gpu_commands, [None, None], "{label}");
            assert!(!run.daemon.gpu_pending, "{label}: confirmed");
            run.tick();
            let after: &[Option<u8>] = if label == "controlling" { &[None, None, Some(100)] } else { &[None, None] };
            assert_eq!(run.board().gpu_commands, after, "{label}: a duty only under control");
        }
    }

    #[test]
    fn suspend_and_shutdown_confirm_the_hand_back_after_a_refused_duty() {
        for extra in 0..2 {
            let mut run = refused_gpu();
            run.ticks(extra);
            assert!(run.daemon.gpu_error.is_some(), "{extra}");
            run.daemon.request(Request::Suspending, run.now());
            assert_eq!(run.board().gpu_commands.last(), Some(&None));
            assert!(!run.daemon.gpu_pending && run.daemon.gpu_error.is_none(), "{extra}");
            assert!(!run.tick().message().contains("NVIDIA"));
            let mut run = refused_gpu();
            run.ticks(extra);
            let block = *run.daemon.shutdown("test");
            assert_eq!(run.board().gpu_commands.last(), Some(&None));
            assert!(!run.daemon.gpu_pending);
            assert!(!block.message().contains("NVIDIA"), "{}", block.message());
        }
    }

    /// Every sequence of five requests, each wanting a duty or none, where the board accepts
    /// everything, refuses duties or is offline.
    #[test]
    fn no_gpu_duty_follows_a_failure_without_a_confirmed_hand_back_between() {
        const STEPS: u32 = 5;
        for sequence in 0..6usize.pow(STEPS) {
            let mut run = Run::new(warm());
            let mut unconfirmed = false;
            let mut rest = sequence;
            for step in 0..STEPS {
                let (wanted, outcome) = (rest % 2 == 1, rest / 2 % 3);
                rest /= 6;
                run.board().gpu_refuses = (outcome == 1).then_some(REFUSED);
                run.board().gpu_offline = outcome == 2;
                run.board().gpu_commands.clear();
                let succeeded = run.daemon.set_gpu(wanted.then_some(60));
                let sent = std::mem::take(&mut run.board().gpu_commands);
                let context = format!("sequence {sequence}, step {step}: {sent:?}");
                assert!(sent.len() <= 1, "{context}");
                assert!(!unconfirmed || sent == [None], "only a hand-back after a failure: {context}");
                if !sent.is_empty() {
                    unconfirmed = !succeeded;
                }
                assert!(!unconfirmed || run.daemon.gpu_pending, "{context}");
                // Shown from a failure until a duty succeeds, or a hand-back does and no duty is wanted.
                let cleared = !unconfirmed && (!wanted || sent == [Some(60)]);
                assert_eq!(run.daemon.gpu_error.is_none(), cleared, "{context}");
            }
        }
    }

    #[test]
    fn a_missing_gpu_reading_hands_back_and_the_hold_continues_when_it_returns() {
        let (mut run, _) = hot_gpu();
        for missing in [None, Some(0.0), Some(120.0), Some(f32::NAN)] {
            assert_eq!(gpu_duty_at(&mut run, missing), None, "{missing:?}: automatic at once");
            assert_eq!(gpu_duty_at(&mut run, 72.0), Some(100), "after {missing:?}");
        }
        gpu_duty_at(&mut run, None);
        assert_eq!(gpu_duty_at(&mut run, 70.0), Some(73));
    }

    #[test]
    fn reload_reassignment_pause_and_sleep_neither_drop_the_gpu_hold_nor_make_it_bounce() {
        let (mut run, cfg) = hot_gpu();
        for mtime in 1..=5 {
            run.daemon.apply_config(Ok((cfg.clone(), mtime, Name::default())));
            assert_eq!(gpu_duty_at(&mut run, 72.0), Some(100), "reload {mtime}");
        }
        // The curve is unassigned and assigned again.
        run.daemon.apply_config(Ok((graphics_config(), 6, Name::default())));
        assert_eq!(gpu_duty_at(&mut run, 72.0), None);
        run.daemon.apply_config(Ok((cfg, 7, Name::default())));
        assert_eq!(gpu_duty_at(&mut run, 72.0), Some(100));
        for (stop, resume) in [(Request::Pause, Request::Resume), (Request::Suspending, Request::ResumedFromSleep)] {
            run.daemon.request(stop, run.now());
            assert_eq!(gpu_duty_at(&mut run, 72.0), None, "{stop:?} hands back");
            run.daemon.request(resume, run.now());
            assert_eq!(gpu_duty_at(&mut run, 72.0), Some(100), "after {resume:?}");
        }
        // Readings are followed while paused: a card that cooled there starts on its curve, and
        // one that got hot there starts at full duty.
        for (paused_at, after) in [(65.0, Some(79)), (80.0, Some(100))] {
            run.daemon.request(Request::Pause, run.now());
            assert_eq!(gpu_duty_at(&mut run, paused_at), None);
            run.daemon.request(Request::Resume, run.now());
            assert_eq!(gpu_duty_at(&mut run, 72.0), after, "paused at {paused_at} °C");
        }
    }

    #[test]
    fn the_gpu_curve_restarts_like_the_headers_after_sleep_pause_and_fan_control() {
        type Step = fn(&mut Run);
        let breaks: [(&str, Step, Step); 3] = [
            ("sleep", |run| run.daemon.request(Request::Suspending, run.now()), |run| run.daemon.request(Request::ResumedFromSleep, run.now())),
            ("pause", |run| run.daemon.request(Request::Pause, run.now()), |run| run.daemon.request(Request::Resume, run.now())),
            ("Fan Control", |run| run.board().fan_control = true, |run| run.board().fan_control = false),
        ];
        for (label, stop, resume) in breaks {
            for (before, after) in [(72.0, 50.0), (50.0, 72.0)] {
                // The same curve and response on the GPU and on a header.
                let mut cfg = graphics_config();
                cfg.nvidia_profile = Some("Graphics".into());
                cfg.profiles.last_mut().unwrap().function = Config::example().profiles[0].function.clone();
                let twin = cfg.channels.iter_mut().find(|channel| channel.index == 2).unwrap();
                twin.profile = Some("Graphics".into());
                twin.min_duty = 0;
                let mut run = Run::with_config(cfg, Fake { gpu: Some(before), ..warm() });
                run.ticks(90);
                stop(&mut run);
                run.board().gpu = Some(after);
                run.ticks(300);
                assert_eq!(run.board().gpu_commands.last(), Some(&None), "{label} hands back");
                resume(&mut run);
                for second in 1..=60 {
                    let header = run.tick().channels[2].applied_duty;
                    let gpu = run.board().gpu_commands.last().unwrap().unwrap_or(0);
                    assert_eq!(f32::from(gpu), header, "{label}, {before} to {after} °C, +{second} s");
                }
            }
        }
    }

    #[test]
    fn nvidia_is_opt_in_and_yields_on_stop_loss_pause_sleep_and_competing_writer() {
        let mut cfg = graphics_config();
        let mut off = Run::with_config(cfg.clone(), warm());
        off.tick();
        assert!(off.board().gpu_commands.is_empty());
        cfg.nvidia_profile = Some("Graphics".into());
        cfg.validate().unwrap();
        let mut run = Run::with_config(cfg, warm());
        run.tick();
        assert!(run.board().gpu_commands.is_empty());
        run.board().gpu = Some(65.0);
        run.tick();
        assert_eq!(run.board().gpu_commands.last(), Some(&Some(60)));
        run.board().gpu = Some(45.0);
        run.tick();
        assert_eq!(run.board().gpu_commands.last(), Some(&None));
        run.board().gpu = Some(76.0);
        run.tick();
        assert_eq!(run.board().gpu_commands.last(), Some(&Some(100)));
        run.board().gpu = None;
        run.tick();
        assert_eq!(run.board().gpu_commands.last(), Some(&None));
        run.board().gpu = Some(65.0);
        for (stop, resume) in [(Request::Pause, Request::Resume), (Request::Suspending, Request::ResumedFromSleep)] {
            run.ticks(5);
            assert!(run.board().gpu_commands.last().unwrap().is_some());
            run.daemon.request(stop, run.now());
            assert_eq!(run.board().gpu_commands.last(), Some(&None));
            run.daemon.request(resume, run.now());
        }
        run.tick();
        run.board().fan_control = true;
        run.tick();
        assert_eq!(run.board().gpu_commands.last(), Some(&None));
        run.board().fan_control = false;
        run.tick();
        run.daemon.shutdown("test");
        assert_eq!(run.board().gpu_commands.last(), Some(&None));
    }

    #[test]
    fn gpu_hand_back_never_precedes_the_motherboard_on_pause_or_sleep() {
        for request in [Request::Pause, Request::Suspending] {
            let mut run = Run::new(warm());
            run.tick();
            assert_ne!(run.board().manual, 0);
            assert!(run.daemon.set_gpu(Some(60)));
            run.board().check_release_order = true;
            run.daemon.request(request, run.now());
            assert_eq!(run.board().gpu_commands.last(), Some(&None));
        }
    }

    #[test]
    fn driver_outage_keeps_cpu_control_and_fails_gpu_dependents_safe_then_recovers() {
        let mut run = Run::new(warm());
        run.ticks(6);
        run.board().gpu = None;
        run.ticks(5);
        let lost = run.tick();
        assert!(lost.gpu_core.is_nan());
        assert_eq!(lost.channels[2].applied_duty, 100.0);
        assert!(lost.channels[0].applied_duty < 100.0);
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        run.board().gpu = Some(45.0);
        run.ticks(30);
        let recovered = run.tick();
        assert_eq!(recovered.gpu_core, 45.0);
        assert!(recovered.channels[2].applied_duty < 100.0);
    }

    #[test]
    fn a_paused_engine_reports_unconfirmed_gpu_release_until_reconnected() {
        let mut run = Run::new(warm());
        run.tick();
        assert!(run.daemon.set_gpu(Some(60)));
        run.board().gpu_offline = true;
        run.daemon.request(Request::Pause, run.now());
        let paused = run.tick();
        assert!(paused.message().contains("NVIDIA"), "{}", paused.message());
        assert!(!paused.message().contains("controls no fan"));
        assert_eq!(run.board().manual, 0);
        run.board().gpu_offline = false;
        assert!(run.tick().message().contains("controls no fan"));
    }

    #[test]
    fn a_panicked_motherboard_release_still_retries_the_gpu() {
        let mut run = panicking_stop(warm());
        assert!(run.daemon.set_gpu(Some(60)));
        let (outcome, _) = run.daemon.stop("test");
        assert_eq!(run.board().gpu_commands, [Some(60), None]);
        assert_eq!(outcome, StopOutcome::PanicRecovered);
    }

    fn warm() -> Fake {
        Fake { cpu: Some(50.0), gpu: Some(45.0), ..Fake::default() }
    }

    #[test]
    #[ignore = "measures steady-state daemon ticks on the fake Z790 board"]
    fn perf_fake_ticks() {
        measure_ticks(None);
    }

    #[test]
    #[ignore = "includes real process and file checks with the fake board"]
    fn perf_combined_ticks() {
        crate::config_file::tests::with_perf_config("perf-combined", |file| measure_ticks(Some(file)));
    }

    fn measure_ticks(mut file: Option<&mut crate::config_file::ConfigFile>) -> u32 {
        let mut run = Run::new(warm());
        let history = HistoryBlock::boxed();
        let mut status = StatusBlock::default();
        let mut tick = |run: &mut Run| {
            run.secs += 1;
            let block = run.daemon.tick(run.now(), run.secs * 1000, Some(&history));
            // SAFETY: status is private writable memory in place of the mapped section.
            unsafe { fanctl_core::status::publish(&mut status, block) };
            std::hint::black_box(run.daemon.tray_text());
            std::hint::black_box(run.daemon.take_stall_alerts());
        };
        // Exclude initial ownership, history reset and curve warmup.
        for _ in 0..100 { tick(&mut run); }
        run.board().calls = Calls::default();
        let combined = file.is_some();
        if combined {
            run.board().process_list = Some(crate::procs::ProcessList::default());
        }
        let label = if combined { "daemon with process and config checks" } else { "fake daemon + status/history + tooltip" };
        let n = crate::perf::measure(label, if combined { 10000 } else { 100000 }, || {
            if let Some(file) = file.as_deref_mut() {
                for _ in 0..2 {
                    run.daemon.check_between_ticks(run.now());
                    assert!(file.poll().is_none());
                }
            }
            tick(&mut run);
        });
        let calls = &run.daemon.board.calls;
        let per_tick = |count: u32| f64::from(count) / f64::from(n);
        let snapshots = per_tick(calls.snapshots);
        let ec_calls = fanctl_hw::nct6687d::idle_snapshot_executor_calls() as f64;
        let msr_calls = fanctl_hw::cpu_temp::package_temperature_executor_calls() as f64;
        println!("per tick: process checks {}, ISA wait/release pairs {}, idle EC IOCTLs {}, MSR IOCTLs {}, GPU samples {} (one lookup and one NVML temperature query each)",
                 per_tick(calls.process_checks), snapshots, ec_calls * snapshots,
                 msr_calls * per_tick(calls.cpu), per_tick(calls.gpu));
        assert_eq!(run.ops().len(), 2 * CONTROLLED.len(), "only the initial takes and writes");
        if let Some(list) = run.board().process_list.as_ref() {
            list.report_calls(n);
        }
        n
    }

    /// The example config controls 0, 1, 2, 3 and 4; 5, 6 and 7 stay with the BIOS.
    const CONTROLLED: [usize; 5] = [0, 1, 2, 3, 4];

    #[test]
    fn a_pump_stall_alerts_once_and_rearms_after_recovery() {
        let mut run = Run::new(warm());
        run.board().stopped = 1 << 1;
        for _ in 0..25 {
            assert_eq!(run.tick().channels[1].stalled, 0);
        }
        assert_eq!(run.tick().channels[1].stalled, 1);
        let alerts = run.daemon.take_stall_alerts();
        assert_eq!(alerts.iter().flatten().count(), 1);
        assert_eq!(alerts[1].as_ref().unwrap().title(), "The pump has stopped");
        run.ticks(10);
        assert!(run.daemon.take_stall_alerts().iter().all(Option::is_none));
        assert_eq!(logged("The pump has stopped"), 1);
        run.board().stopped = 0;
        for _ in 0..5 {
            assert_eq!(run.tick().channels[1].stalled, 1);
        }
        assert_eq!(run.tick().channels[1].stalled, 0);
        run.board().stopped = 1 << 1;
        run.ticks(11);
        assert!(run.daemon.take_stall_alerts()[1].is_some());
    }

    #[test]
    fn only_a_successful_stop_clears_a_stall_without_positive_rpm() {
        let mut run = Run::new(warm());
        run.board().stopped = 1;
        run.ticks(27);
        assert!(run.daemon.stalls[0].stalled);
        let now = run.now();
        let snap = run.board().snapshot();
        for raw in [None, Some(percent_to_raw(20)), Some(0)] {
            let before = run.daemon.last_raw;
            run.daemon.last_raw[0] = raw;
            run.daemon.check_stalls(now, TEST_BOARD.headers, snap.as_ref(), None, &before);
            assert_eq!(run.daemon.stalls[0].stalled, raw != Some(0));
        }
        assert!(run.daemon.take_stall_alerts()[0].is_none());
        assert_eq!(run.tick().channels[0].stalled, 0);
        run.ticks(10);
        assert_eq!(run.tick().channels[0].stalled, 1);
        assert!(run.daemon.take_stall_alerts()[0].is_some());
    }

    #[test]
    fn reload_running_header_does_not_postpone_a_stall() {
        let mut cfg = Config::example();
        cfg.profiles[0].sensor = "cpu_package".into();
        cfg.profiles[0].curve = fanctl_core::config::Curve::Flat;
        cfg.profiles[0].speed_profile = vec![(0., 35)];
        cfg.profiles[0].function = Default::default();
        cfg.channels[0].start_duty = 75;
        cfg.channels[0].start_duration_ms = 10_000;
        let mut run = Run::with_config(cfg.clone(), warm());
        run.ticks(30);
        run.board().stopped = 1;
        run.ticks(5);
        cfg.profiles[0].speed_profile[0].1 = 36;
        run.daemon.apply_config(Ok((cfg, 1, Name::default())));
        run.ticks(4);
        assert_eq!(run.tick().channels[0].stalled, 0);
        assert_eq!(run.tick().channels[0].stalled, 1);
        assert!(run.daemon.take_stall_alerts()[0].is_some());
    }

    #[test]
    fn a_delayed_restart_excludes_the_start_pulse_from_stall_timing() {
        let mut cfg = Config::example();
        cfg.profiles[0].sensor = "cpu_package".into();
        cfg.profiles[0].curve = fanctl_core::config::Curve::Linear;
        cfg.profiles[0].function = Default::default();
        cfg.profiles[0].speed_profile = vec![(40., 0), (60., 35)];
        cfg.channels[0].min_duty = 0;
        cfg.channels[0].start_duty = 60;
        cfg.channels[0].start_duration_ms = 8000;
        cfg.channels[0].stop_duty = 26;
        let mut run = Run::with_config(cfg, warm());
        run.board().cpu = Some(40.);
        run.board().stopped = 1;
        run.ticks(30);
        assert_eq!(run.daemon.last_raw[0], Some(0));
        run.board().cpu = Some(60.);
        assert_eq!(run.tick().channels[0].applied_duty, 60.);
        run.ticks(7);
        assert_eq!(run.tick().channels[0].applied_duty, 35.);
        run.ticks(8);
        assert_eq!(run.tick().channels[0].stalled, 0);
        assert_eq!(run.tick().channels[0].stalled, 1);
        assert!(run.daemon.take_stall_alerts()[0].is_some());
        run.board().cpu = Some(40.);
        let stopped = run.tick().channels[0];
        assert_eq!(stopped.applied_duty, 0.);
        assert_eq!(stopped.stalled, 0);
    }

    #[test]
    fn a_prewrite_rpm_at_low_duty_does_not_start_the_stall_clock() {
        let mut run = Run::new(warm());
        run.tick();
        run.board().stopped = 1;
        let mut before = run.daemon.last_raw;
        before[0] = Some(percent_to_raw(20));
        let now = run.now() + Duration::from_secs(60);
        let snap = run.board().snapshot();
        run.daemon.check_stalls(now, TEST_BOARD.headers, snap.as_ref(), None, &before);
        assert!(run.daemon.stalls[0].since.is_none());
        before[0] = Some(255);
        run.daemon.check_stalls(now, TEST_BOARD.headers, snap.as_ref(), None, &before);
        assert_eq!(run.daemon.stalls[0].since, Some(now));
    }

    #[test]
    fn disabled_tach_low_duty_and_bios_control_do_not_stall() {
        let mut config = Config::example();
        config.channels[0].tach = false;
        config.channels[4].profile = Some("CPU".into());
        config.channels[4].min_duty = 0;
        config.profiles[0].speed_profile.iter_mut().for_each(|point| point.1 = 29);
        let mut run = Run::with_config(config, warm());
        run.board().stopped = (1 << 0) | (1 << 4) | (1 << 5);
        run.ticks(40);
        assert_eq!(run.daemon.last_raw[4], Some(percent_to_raw(29)));
        assert!(run.tick().channels.iter().all(|channel| channel.stalled == 0));
        assert!(run.daemon.take_stall_alerts().iter().all(Option::is_none));
    }

    #[test]
    fn identify_and_missing_readings_break_the_stall_timer() {
        let mut run = Run::new(warm());
        run.board().stopped = 1;
        run.ticks(25);
        run.daemon.request(Request::Identify(0), run.now());
        run.ticks(13);
        run.board().busy = true;
        assert_eq!(run.tick().channels[0].stalled, 0);
        run.board().busy = false;
        run.ticks(10);
        assert_eq!(run.tick().channels[0].stalled, 1);
        run.daemon.request(Request::Pause, run.now());
        assert_eq!(run.tick().channels[0].stalled, 0);
    }

    #[test]
    fn motherboard_temperature_inputs_are_independent_of_cpu_and_missing_on_busy_bus() {
        use fanctl_core::config::{CustomSensor, SensorKind};
        let board = BoardIdentity::from_strings("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2");
        let mut cfg = Config::generic_for(board.description.unwrap());
        for input in fanctl_core::config::BOARD_INPUTS {
            cfg.sensors.push(CustomSensor { name: format!("Board T{input}"), kind: SensorKind::BoardTemperature { input } });
        }
        cfg.validate_for_board(board.description).unwrap();
        assert!(cfg.validate_for_board(Some(TEST_BOARD)).is_err());
        let mut run = Run::with_identity(cfg, warm(), board);
        let block = run.tick();
        assert_eq!(block.sensors[0].value, 50.0);
        assert_eq!(block.sensors[1].value, 37.0);
        assert_eq!(block.sensors[2].value, 43.0);
        assert_eq!(block.sensors[3].value, 39.0);
        run.board().busy = true;
        let block = run.tick();
        assert!(block.sensors[2].value.is_nan());
        assert_eq!(block.sensors[0].value, 50.0);
    }

    #[test]
    fn history_uses_all_engine_sensors_and_fresh_fake_board_readings() {
        let mut run = Run::new(warm());
        let mut config = Config::example();
        config.channels.pop(); // Preserve the physical name for an unconfigured header.
        while config.sensors.len() < history::SENSORS - history::RAW_SENSORS {
            let mut sensor = config.sensors[0].clone();
            sensor.name = format!("Average {}", config.sensors.len());
            config.sensors.push(sensor);
        }
        run.daemon.apply_config(Ok((config, 1, Name::default())));
        let section = HistoryBlock::boxed();
        let mut copy = history::History::default();
        let pid = run.daemon.tick(run.t0, 0, Some(&section)).pid;
        run.daemon.tick(run.t0 + Duration::from_millis(200), 200, Some(&section));
        assert!(section.read(pid, &mut copy));
        assert_eq!(copy.len(), 1);
        assert_eq!(copy.names().unwrap().get(history::SENSORS), "CPU fan");
        assert_eq!(copy.names().unwrap().get(history::SENSORS + 7), "SYS_FAN6");
        assert!(copy.names().unwrap().get(history::SENSORS + 8).is_empty());
        assert_eq!(copy.names().unwrap().get(history::SENSORS - 1), "Average 29");
        assert_eq!(copy.value(history::SENSORS - 1, 0, false), 50.0);
        assert!((copy.value(history::SENSORS, 0, false) - 8000.0 / 255.0).abs() < 0.001);
        assert!(copy.value(history::SENSORS + 3, 0, true).is_nan()); // Front has no tach.
        assert!(copy.value(history::SENSORS + 3, 0, false).is_finite());
        assert!(copy.value(history::SENSORS + 8, 0, false).is_nan()); // Outside the board.

        run.board().busy = true;
        run.board().gpu = None;
        run.daemon.tick(run.t0 + Duration::from_secs(2), 2000, Some(&section));
        assert!(section.read(pid, &mut copy));
        assert_eq!(copy.len(), 3);
        assert!(copy.value(0, 1, false).is_nan()); // skipped second
        assert!(copy.value(1, 0, false).is_nan()); // missing GPU
        assert!(copy.value(history::SENSORS, 0, false).is_nan()); // no fresh PWM
        assert!(copy.value(history::SENSORS, 0, true).is_nan()); // no fresh tach
        assert_eq!(copy.value(history::SENSORS, 2, true), 900.0);
    }

    #[test]
    fn history_names_follow_a_configuration_switch_between_samples() {
        let mut run = Run::new(warm());
        let section = HistoryBlock::boxed();
        let mut copy = history::History::default();
        let now = run.now();
        let pid = run.daemon.tick(now, 0, Some(&section)).pid;
        assert!(section.read(pid, &mut copy));
        assert_eq!(copy.names().unwrap().get(history::RAW_SENSORS), "CPU Avg");
        assert!(copy.value(history::RAW_SENSORS, 0, false).is_finite());

        let mut next = Config::example();
        next.channels[0].name = "Night CPU fan".into();
        let mut quiet_cpu = next.sensors[0].clone();
        quiet_cpu.name = "Quiet CPU".into();
        next.sensors.insert(0, quiet_cpu);
        assert!(next.validate_for_board(Some(TEST_BOARD)).is_ok());
        run.daemon.apply_config(Ok((next, 1, Name::default())));
        run.daemon.tick(now + Duration::from_millis(250), 250, Some(&section));
        assert!(section.read(pid, &mut copy));
        assert_eq!(copy.names().unwrap().get(history::RAW_SENSORS), "Quiet CPU");
        assert_eq!(copy.names().unwrap().get(history::SENSORS), "Night CPU fan");
        assert_eq!(copy.len(), 1);
        assert!(copy.value(history::RAW_SENSORS, 0, false).is_nan());
        assert_eq!(copy.value(0, 0, false), 50.0);
        assert_eq!(copy.value(history::SENSORS, 0, true), 900.0);

        run.daemon.tick(now + Duration::from_secs(1), 1000, Some(&section));
        assert!(section.read(pid, &mut copy));
        assert_eq!(copy.len(), 2);
        assert_eq!(copy.value(history::RAW_SENSORS, 0, false), 50.0);
        assert!(copy.value(history::RAW_SENSORS, 1, false).is_nan());
    }

    #[test]
    fn percent_and_pump_floor() {
        assert_eq!(percent_to_raw(0), 0);
        assert_eq!(percent_to_raw(50), 128);
        assert_eq!(percent_to_raw(100), 255);
        assert_eq!(percent_to_raw(200), 255);
        assert_eq!(duty_to_raw(TEST_BOARD.headers[1], 10), 128, "the pump never goes below 50 %");
        assert_eq!(duty_to_raw(TEST_BOARD.headers[0], 10), 26);
    }

    #[test]
    fn unknown_board_stays_on_bios_even_after_resume_and_identify() {
        let mut run = Run::with_identity(Config::example(), warm(), BoardIdentity::from_strings("Unknown vendor", "Unknown model"));
        let now = run.now();
        run.daemon.request(Request::Resume, now);
        run.daemon.request(Request::Identify(0), now);
        run.daemon.request(Request::ResumedFromSleep, now);
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Failed);
        assert_eq!(status.channel_count(), 0);
        assert_eq!(status.board_name(), "Unknown model");
        assert!(status.message().contains("unsupported board: Unknown model"));
        assert!(status.message().contains("docs/ADDING-A-BOARD.md"));
        assert_eq!(logged("unsupported board: Unknown model"), 1);
        assert!(run.ops().is_empty());
        run.daemon.shutdown("test exit");
        assert!(run.ops().is_empty());
    }

    #[test]
    fn gigabyte_v2_only_takes_the_requested_pump_and_restores_it() {
        let id = BoardIdentity::from_strings("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2");
        let mut cfg = Config::generic_for(id.description.unwrap());
        cfg.channels.retain(|ch| ch.index == 3);
        cfg.channels[0].profile = Some("CPU".into());
        cfg.channels[0].min_duty = 0;
        cfg.channels[0].stop_duty = 60;
        let now = Instant::now();
        let mut daemon = Daemon::new(warm(), &id, cfg, 0, None, now, quiet);
        let status = daemon.tick(now, 0, None);
        assert_eq!(status.channel_count(), 5);
        assert_eq!(status.channels[3].applied_duty, 50.0);
        assert_eq!(daemon.board.ops, [Op::Take(3), Op::Write(3, 128)]);
        daemon.shutdown("test exit");
        assert!(matches!(daemon.board.ops.last(), Some(Op::Restore(3, _))));
    }

    #[test]
    fn confirmed_case_fan_on_a_dual_header_can_stop() {
        let id = BoardIdentity::from_strings("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2");
        let mut cfg = Config::generic_for(id.description.unwrap());
        cfg.channels.retain(|ch| ch.index == 3);
        cfg.channels[0].case_fan = true;
        cfg.channels[0].profile = Some("Case".into());
        cfg.channels[0].min_duty = 0;
        cfg.channels[0].stop_duty = 60;
        cfg.validate_for_board(id.description).unwrap();
        let now = Instant::now();
        let mut daemon = Daemon::new(warm(), &id, cfg, 0, None, now, quiet);
        let status = daemon.tick(now, 0, None);
        assert_eq!(status.channels[3].applied_duty, 0.0);
        assert_eq!(daemon.board.ops, [Op::Take(3), Op::Write(3, 0)]);
        daemon.shutdown("test exit");
        assert!(matches!(daemon.board.ops.last(), Some(Op::Restore(3, _))));
    }

    #[test]
    fn the_last_channel_can_be_a_pump() {
        use fanctl_core::board::HeaderRole;
        use fanctl_core::config::Channel;

        const SYSTEM: Header = Header { name: "FAN", has_tach: true, role: HeaderRole::System };
        static HEADERS: [Header; CHANNEL_COUNT] = {
            let mut headers = [SYSTEM; CHANNEL_COUNT];
            headers[15] = Header { name: "PUMP", role: HeaderRole::Pump, ..SYSTEM };
            headers
        };
        static BOARD: BoardDescription = BoardDescription {
            name: "Test board", manufacturer: "Test vendor", product: "Test model",
            chip: "Test chip", headers: &HEADERS,
        };
        let id = BoardIdentity { name: BOARD.name.into(), description: Some(&BOARD) };
        let mut config = Config::example();
        config.channels = vec![Channel {
            index: 15, name: "PUMP".into(), profile: Some(config.profiles[0].name.clone()), min_duty: 0, start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false, tach: true,
        }];
        let now = Instant::now();
        let mut daemon = Daemon::new(warm(), &id, config, 0, None, now, quiet);
        let history = HistoryBlock::boxed();
        let block = *daemon.tick(now, 0, Some(&history));
        assert_eq!(block.channel_count(), 16);
        let mut copy = history::History::default();
        assert!(history.read(block.pid, &mut copy));
        assert_eq!(copy.names().unwrap().get(history::SENSORS + 15), "PUMP");
        assert_eq!(copy.value(history::SENSORS + 15, 0, true), 900.0);
        assert_eq!(block.channels[15].applied_duty, 50.0);
        assert_eq!(daemon.board.ops, [Op::Take(15), Op::Write(15, 128)]);
        daemon.shutdown("test exit");
        assert_eq!(daemon.board.ops.last(), Some(&Op::Restore(15, 143)));
    }

    #[test]
    fn write_rule() {
        assert!(needs_write(true, Some(10), 10, true, Some(true)));
        assert!(needs_write(false, None, 10, false, None));
        assert!(needs_write(false, Some(9), 10, true, Some(true)));
        assert!(!needs_write(false, Some(10), 10, true, Some(true)));
        assert!(!needs_write(false, Some(10), 10, true, None), "an unknown mode bit (busy bus) is no reason");
        assert!(needs_write(false, Some(10), 10, true, Some(false)), "the BIOS took it back");
    }

    #[test]
    fn takes_each_controlled_header_once_then_writes_only_changes() {
        let mut run = Run::new(warm());
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Running);
        let ops = run.ops();
        for channel in CONTROLLED {
            assert!(ops.contains(&Op::Take(channel)), "{channel} taken");
            assert!(ops.iter().any(|op| matches!(op, Op::Write(c, _) if *c == channel)), "{channel} written");
        }
        assert!(!ops.iter().any(|op| matches!(op, Op::Take(5) | Op::Take(7) | Op::Write(5, _) | Op::Write(7, _))));
        // Steady temperatures: nothing more to write.
        run.ticks(10);
        assert_eq!(run.ops(), vec![]);
    }

    #[test]
    fn a_never_seen_gpu_writes_full_duty_on_the_first_eligible_tick() {
        let mut run = Run::new(Fake { cpu: Some(50.0), gpu: None, ..Fake::default() });
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Running);
        assert!(run.ops().contains(&Op::Write(2, 255)));
        assert!(status.channels[0].applied_duty < 100.0);
        assert_eq!(status.channels[2].applied_duty, 100.0);
        run.ticks(5);
        run.board().gpu = Some(45.0);
        assert_eq!(run.tick().state(), EngineState::Running);
    }

    #[test]
    fn sustained_startup_gpu_loss_keeps_affected_fans_at_full_duty() {
        let mut run = Run::new(Fake { cpu: Some(50.0), gpu: None, ..Fake::default() });
        for _ in 0..30 { assert_eq!(run.tick().channels[2].applied_duty, 100.0); }
        assert_eq!(run.daemon.mode(), Mode::Controlling);
    }

    #[test]
    fn a_config_that_reads_no_gpu_takes_the_fans_on_the_first_tick() {
        // The built-in default reads no GPU, so there is nothing to wait for: the CPU header
        // and the pump are taken and written right away.
        let mut run = Run::with_config(Config::generic(), Fake { cpu: Some(50.0), gpu: None, ..Fake::default() });
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Running);
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        let ops = run.ops();
        assert!(ops.contains(&Op::Take(0)), "CPU_FAN taken on the first tick");
        assert!(ops.contains(&Op::Take(1)), "PUMP_FAN taken on the first tick");
        assert!(!ops.iter().any(|op| matches!(op, Op::Take(2) | Op::Take(7))), "the system headers stay with the BIOS");
        assert!(logged("reads no GPU temperature") == 1, "said once in the log");
    }

    #[test]
    fn fan_control_running_at_start_means_hands_off_until_it_exits() {
        let mut run = Run::new(Fake { fan_control: true, ..warm() });
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Paused);
        assert!(status.message().contains("Fan Control"));
        run.ticks(10);
        assert_eq!(run.ops(), vec![]);
        run.board().fan_control = false;
        run.ticks(5); // the next check
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        assert!(run.ops().contains(&Op::Take(0)));
    }

    #[test]
    fn fan_control_starting_later_gets_every_fan_back() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        run.board().fan_control = true;
        run.tick();
        let ops = run.ops();
        for channel in CONTROLLED {
            assert!(ops.contains(&Op::Restore(channel, 128 + channel as u8)), "{channel} restored with its saved value");
        }
        assert_eq!(run.board().manual, 0);
        assert!(CONTROLLED.iter().all(|&c| !run.daemon.is_taken(c)));
    }

    #[test]
    fn identify_countdown_does_not_advance_other_profiles() {
        for ms in [500, 1000, 5000] {
            let mut cfg = Config::example();
            cfg.poll_interval_ms = ms;
            let mut run = Run::with_config(cfg, warm());
            run.tick();
            let now = run.now();
            let commands = run.daemon.commands;
            let samples = run.board().calls.cpu;
            run.daemon.request(Request::Identify(6), now);
            for half_second in 1..=9 {
                run.daemon.identify_tick(now + Duration::from_millis(500 * half_second), 0);
            }
            assert_eq!(run.daemon.commands, commands);
            assert_eq!(run.board().calls.cpu, samples);
            assert_eq!(run.daemon.poll_interval().as_millis(), u128::from(ms));
        }
    }

    #[test]
    fn slow_sensor_polls_hand_back_on_the_half_second_timer() {
        let mut config = Config::example();
        config.poll_interval_ms = 5000;
        let mut run = Run::with_config(config, warm());
        run.tick();
        run.ops();
        run.board().fan_control = true;
        run.daemon.check_between_ticks(run.now() + Duration::from_millis(500));
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::FanControl));
        assert_eq!(run.board().manual, 0);
        assert_eq!(run.ops().len(), CONTROLLED.len());
        assert_eq!(run.board().calls.snapshots, 1, "no extra sensor tick");
    }

    #[test]
    fn pause_and_resume() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        assert_eq!(run.ops().len(), CONTROLLED.len(), "one restore per taken header");
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Paused);
        assert!(status.channels[0].applied_duty.is_nan(), "a paused fan shows no applied duty");
        assert_eq!(run.ops(), vec![]);
        run.daemon.request(Request::Resume, now);
        run.tick();
        let ops = run.ops();
        assert!(ops.contains(&Op::Take(0)));
        assert!(ops.iter().any(|op| matches!(op, Op::Write(1, raw) if *raw >= duty_to_raw(TEST_BOARD.headers[1], 60))));
    }

    #[test]
    fn an_incomplete_scan_before_a_write_hands_back_and_blocks_resume() {
        let mut run = Run::new(Fake { scan_fails_after: Some(2), ..warm() });
        run.tick();
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::ScanFailed));
        assert_eq!(run.board().manual, 0);
        assert!(run.ops().contains(&Op::Restore(0, 128)));
        run.tick();
        assert!(run.ops().is_empty());
        run.board().scan_fails_after = None;
        run.tick();
        assert!(run.daemon.is_taken(0));
    }

    #[test]
    fn a_header_the_bios_took_back_is_written_again() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        run.board().manual &= !(1 << 2); // the BIOS has SYS_FAN1 again
        run.board().firmware_command = Some(211);
        run.tick();
        let ops = run.ops();
        assert!(matches!(&ops[..], [Op::Take(2), Op::Write(2, _)]));
        run.daemon.request(Request::Pause, run.now());
        assert!(run.ops().contains(&Op::Restore(2, 211)));
    }

    #[test]
    fn a_busy_bus_neither_writes_nor_loses_state() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        run.board().busy = true;
        let status = run.tick();
        assert_eq!(status.channels[0].rpm, 900, "the last reading stays shown");
        assert_eq!(run.ops(), vec![]);
    }

    #[test]
    fn a_failed_write_is_retried_and_reported() {
        let mut run = Run::new(Fake { fail_writes: true, ..warm() });
        let status = run.tick();
        assert!(status.message().contains("failed"));
        assert!(status.channels[0].applied_duty.is_nan(), "failed commands are not reported as applied");
        assert_eq!(run.board().manual, 0, "rollback must finish in the failing tick");
        assert!(!run.daemon.is_taken(0));
        run.board().fail_writes = false;
        run.tick();
        assert!(run.ops().iter().filter(|op| matches!(op, Op::Write(..))).count() >= CONTROLLED.len());
    }

    #[test]
    fn failed_restore_invalidates_the_cached_command_and_keeps_the_save() {
        let mut run = Run::new(warm());
        run.tick();
        assert!(run.daemon.last_raw[0].is_some());
        run.board().fail_restores = true;
        assert!(!run.daemon.release(0, run.now()));
        assert!(run.daemon.is_taken(0));
        assert_eq!(run.daemon.last_raw[0], None);
        run.board().fail_restores = false;
        assert!(run.daemon.release(0, run.now()));
    }

    #[test]
    fn suspend_releases_and_wake_preserves_pause_and_checks_coexistence() {
        let mut run = Run::new(warm());
        run.tick();
        run.daemon.request(Request::Suspending, run.now());
        assert_eq!(run.board().manual, 0);
        run.ops();
        run.tick();
        assert!(run.ops().is_empty());
        run.board().fan_control = true;
        run.daemon.request(Request::ResumedFromSleep, run.now());
        run.tick();
        assert_eq!(run.board().manual, 0);
        run.board().fan_control = false;
        run.tick();
        assert!(run.daemon.is_taken(0));
        run.daemon.request(Request::Pause, run.now());
        run.daemon.request(Request::Suspending, run.now());
        run.daemon.request(Request::ResumedFromSleep, run.now());
        run.tick();
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::User));
        assert_eq!(run.board().manual, 0);
    }

    #[test]
    fn resume_from_sleep_rewrites_every_fan() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let now = run.now();
        run.daemon.request(Request::ResumedFromSleep, now);
        run.tick();
        let writes = run.ops().iter().filter(|op| matches!(op, Op::Write(..))).count();
        assert_eq!(writes, CONTROLLED.len());
    }

    #[test]
    fn identify_runs_one_fan_at_full_speed_for_five_seconds() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let now = run.now();
        run.daemon.request(Request::Identify(2), now);
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, 255)]);
        assert_eq!(status.channels[2].identify, 5);
        run.ticks(5);
        let ops = run.ops();
        assert_eq!(ops.len(), 1, "back to its duty once: {ops:?}");
        assert!(matches!(ops[0], Op::Write(2, raw) if raw < 255));
        assert_eq!(run.tick().channels[2].identify, 0);
    }

    #[test]
    fn identify_takes_one_bios_header_and_restores_it_after_five_seconds() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let now = run.now();
        run.daemon.request(Request::Identify(99), now);
        run.daemon.request(Request::Identify(6), now);
        run.daemon.request(Request::Identify(7), now);
        assert_eq!(run.tick().channels[6].identify, 5);
        assert_eq!(run.ops(), vec![Op::Take(6), Op::Write(6, 255)]);
        run.ticks(4);
        assert!(run.ops().is_empty());
        assert_eq!(run.tick().channels[6].identify, 0);
        assert_eq!(run.ops(), vec![Op::Restore(6, 134)]);
        run.daemon.request(Request::Pause, run.now());
        run.ops();
        run.daemon.request(Request::Identify(2), run.now());
        run.tick();
        assert_eq!(run.ops(), vec![]);
    }

    #[test]
    fn fan_control_interrupts_an_identify_and_restores_the_temporary_header() {
        let mut run = Run::new(warm());
        run.tick();
        run.daemon.request(Request::Identify(6), run.now());
        assert_eq!(run.tick().channels[6].identify, 5);
        run.ops();
        run.board().fan_control = true;
        assert_eq!(run.tick().channels[6].identify, 0);
        assert!(run.ops().contains(&Op::Restore(6, 134)));
        assert!(!run.daemon.is_taken(6));
    }

    fn hold(run: &mut Run, channel: usize, duty: Option<u8>) {
        let now = run.now();
        run.daemon.request(Request::Hold(channel, duty), now);
    }

    /// Under control at steady temperatures, the first writes taken off: the engine, and
    /// the raw value the case fans' curve asks for.
    fn steady() -> (Run, u8) {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let curve = run.daemon.last_raw[2].unwrap();
        assert_eq!(curve, percent_to_raw(30));
        (run, curve)
    }

    const NO_HEADERS: [usize; 0] = [];

    fn held(status: &StatusBlock) -> Vec<usize> {
        (0..CHANNEL_COUNT).filter(|&channel| status.channels[channel].held()).collect()
    }

    /// The headers at full duty after a hold.
    fn after_hold(status: &StatusBlock) -> Vec<usize> {
        (0..CHANNEL_COUNT).filter(|&channel| status.channels[channel].after_hold()).collect()
    }

    #[test]
    fn a_hold_replaces_the_curve_until_its_lease_runs_out() {
        let (mut run, curve) = steady();
        hold(&mut run, 2, Some(60));
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(60))]);
        assert_eq!(held(&status), [2]);
        assert_eq!(status.channels[2].identify_seconds(), 0);
        assert_eq!(status.channels[2].applied_duty, 60.0);
        assert_eq!(status.channels[2].target_duty, 30.0, "the curve keeps running unseen");
        // Renewed: it outlasts the lease without another write.
        for _ in 0..3 {
            run.ticks(usize::from(HOLD_SECONDS) / 2);
            hold(&mut run, 2, Some(60));
        }
        assert_eq!(held(&run.tick()), [2]);
        // Not renewed: the last tick inside the lease still holds, the next one ends it.
        run.ticks(usize::from(HOLD_SECONDS) - 2);
        assert_eq!(run.ops(), vec![]);
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, curve)], "the fan ran, so no restart");
        assert_eq!(held(&status), NO_HEADERS);
        assert_eq!(status.channels[2].applied_duty, 30.0);
        assert!(status.message().is_empty(), "{}", status.message());
        assert_eq!(logged("hold SYS_FAN1 at 60%"), 1, "a renewal is not logged");
        assert_eq!(logged("hold on SYS_FAN1 ended: not renewed"), 1);
        assert!(run.daemon.held.iter().all(Option::is_none));
    }

    #[test]
    fn a_hold_changes_duty_and_ends_when_its_sender_says_so() {
        let (mut run, curve) = steady();
        hold(&mut run, 2, Some(60));
        hold(&mut run, 4, Some(100));
        assert_eq!(held(&run.tick()), [2, 4]);
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(60)), Op::Write(4, 255)]);
        hold(&mut run, 2, Some(45));
        run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(45))]);
        hold(&mut run, 2, None);
        assert_eq!(held(&run.tick()), [4], "one header's end leaves the other held");
        assert_eq!(run.ops(), vec![Op::Write(2, curve)]);
        assert_eq!(logged("hold on SYS_FAN1 ended: ended by its sender"), 1);
        // Ending a hold that is not there, and headers the board does not have, do nothing.
        hold(&mut run, 2, None);
        hold(&mut run, 99, None);
        hold(&mut run, 99, Some(50));
        hold(&mut run, usize::MAX, Some(50));
        assert_eq!(held(&run.tick()), [4]);
        assert_eq!(run.ops(), vec![]);
        // Ended and held again before the tick: it goes on as one hold.
        hold(&mut run, 4, None);
        hold(&mut run, 4, Some(100));
        assert_eq!(held(&run.tick()), [4]);
        assert_eq!(run.ops(), vec![]);
    }

    #[test]
    fn a_hold_needs_a_profile_and_an_engine_in_control() {
        // Before the first control tick there is no curve to return to.
        let mut run = Run::new(warm());
        hold(&mut run, 2, Some(60));
        assert_eq!(held(&run.tick()), NO_HEADERS);
        assert!(run.ops().contains(&Op::Write(2, percent_to_raw(30))));
        // A header without a profile stays with the BIOS.
        hold(&mut run, 6, Some(60));
        assert_eq!(held(&run.tick()), NO_HEADERS);
        assert_eq!(run.ops(), vec![]);
        assert!(!run.daemon.is_taken(6));
        // Paused: nothing is taken for a hold.
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        run.ops();
        hold(&mut run, 2, Some(60));
        assert_eq!(held(&run.tick()), NO_HEADERS);
        assert_eq!(run.ops(), vec![]);
        assert_eq!(run.board().manual, 0);
        assert_eq!(logged("hold SYS_FAN"), 0);
    }

    #[test]
    fn a_hold_keeps_the_pump_minimum_but_not_the_configured_one() {
        let (mut run, _) = steady();
        // The pump header's configured minimum is 60%, the CPU fan's 30%.
        hold(&mut run, 1, Some(0));
        hold(&mut run, 0, Some(10));
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(0, percent_to_raw(10)), Op::Write(1, percent_to_raw(50))]);
        assert_eq!(status.channels[1].applied_duty, 50.0);
        assert_eq!(status.channels[0].applied_duty, 10.0);
        hold(&mut run, 1, Some(255));
        run.tick();
        assert_eq!(run.ops(), vec![Op::Write(1, 255)], "a duty above 100% is 100%");
    }

    #[test]
    fn giving_the_fans_back_drops_every_hold() {
        type Way = (&'static str, fn(&mut Run));
        let ways: [Way; 3] = [
            ("pause", |run| {
                let now = run.now();
                run.daemon.request(Request::Pause, now);
                run.daemon.request(Request::Resume, now);
            }),
            ("Fan Control", |run| {
                run.board().fan_control = true;
                run.tick();
                run.board().fan_control = false;
            }),
            ("sleep", |run| {
                let now = run.now();
                run.daemon.request(Request::Suspending, now);
                run.daemon.request(Request::ResumedFromSleep, now);
            }),
        ];
        for (way, give_back) in ways {
            let (mut run, curve) = steady();
            hold(&mut run, 2, Some(60));
            hold(&mut run, 4, Some(0));
            assert_eq!(held(&run.tick()), [2, 4], "{way}");
            give_back(&mut run);
            assert!(run.daemon.held.iter().all(Option::is_none), "{way}");
            assert_eq!(run.daemon.cut_short[2], Some(false), "{way}: it ran faster than before");
            assert_eq!(run.daemon.cut_short[4], Some(true), "{way}: it may rest");
            run.ops();
            // Well inside the old lease: under control again, both follow their curve.
            let status = run.tick();
            assert_eq!(run.daemon.mode(), Mode::Controlling, "{way}");
            assert_eq!(held(&status), NO_HEADERS, "{way}");
            let ops = run.ops();
            assert!(ops.contains(&Op::Write(2, curve)) && ops.contains(&Op::Write(4, curve)), "{way}: {ops:?}");
            assert_eq!(logged("holds ended: mdfan gave the fans back"), 1, "{way}");
            LOGGED.with_borrow_mut(Vec::clear);
        }
        // Stopping the engine hands a held header back like any other.
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(60));
        run.tick();
        let status = *run.daemon.shutdown("test");
        assert_eq!(held(&status), NO_HEADERS);
        assert_eq!(run.board().manual, 0);
    }

    #[test]
    fn a_missing_temperature_reading_ends_every_hold() {
        type Lose = (&'static str, fn(&mut Fake));
        let lose: [Lose; 2] = [("CPU", |fake| fake.cpu = None), ("GPU", |fake| fake.gpu = None)];
        for (source, lose) in lose {
            let (mut run, _) = steady();
            hold(&mut run, 0, Some(60));
            hold(&mut run, 2, Some(60));
            run.tick();
            lose(run.board());
            // The engine bridges three seconds, and so does a hold.
            for _ in 0..3 {
                hold(&mut run, 0, Some(60));
                hold(&mut run, 2, Some(60));
                assert_eq!(held(&run.tick()), [0, 2], "{source}");
            }
            hold(&mut run, 0, Some(60));
            hold(&mut run, 2, Some(60));
            let status = run.tick();
            assert_eq!(held(&status), NO_HEADERS, "{source}");
            assert_eq!(status.message(), "Holds ended: a temperature reading is missing.", "{source}");
            assert!(run.ops().contains(&Op::Write(2, 255)), "{source}: its curve is at full duty");
            // While the reading stays missing a new hold lasts no tick and writes nothing.
            hold(&mut run, 2, Some(20));
            assert_eq!(held(&run.tick()), NO_HEADERS, "{source}");
            assert_eq!(run.ops(), vec![], "{source}");
        }
        // A PC without a GPU reading: there is none to lose.
        LOGGED.with_borrow_mut(Vec::clear);
        let mut run = Run::new(Fake { cpu: Some(50.0), ..Fake::default() });
        run.tick();
        for _ in 0..8 {
            hold(&mut run, 0, Some(60));
            assert_eq!(held(&run.tick()), [0]);
        }
        assert!(!run.daemon.gpu_seen);
        // But the case fans' curve reads it and is at its failsafe: no hold stands in for that.
        assert_eq!(run.daemon.last_raw[2], Some(255));
        run.ops();
        hold(&mut run, 0, Some(60));
        hold(&mut run, 2, Some(20));
        let status = run.tick();
        assert_eq!(held(&status), [0]);
        assert_eq!(run.ops(), vec![]);
        assert_eq!(status.message(), "No hold now: the curve's temperature input is missing or at 100 °C.");
        assert_eq!(logged("hold SYS_FAN1"), 0);
    }

    #[test]
    fn a_temperature_at_the_curves_failsafe_point_ends_every_hold() {
        assert_eq!(HOLD_MAX_C, 100.0, "the log and status texts name it");
        type Heat = (&'static str, fn(&mut Fake, f32));
        let heat: [Heat; 2] = [("CPU", |fake, temp| fake.cpu = Some(temp)), ("GPU", |fake, temp| fake.gpu = Some(temp))];
        for (source, heat) in heat {
            let (mut run, _) = steady();
            hold(&mut run, 2, Some(20));
            run.tick();
            heat(run.board(), 99.9);
            hold(&mut run, 2, Some(20));
            assert_eq!(held(&run.tick()), [2], "{source}: below the limit");
            assert_eq!(run.daemon.last_raw[2], Some(percent_to_raw(20)), "{source}");
            heat(run.board(), 100.0);
            hold(&mut run, 2, Some(20));
            let status = run.tick();
            assert_eq!(held(&status), NO_HEADERS, "{source}");
            assert_eq!(status.message(), "Holds ended: a temperature reached 100 °C.", "{source}");
            assert_eq!(logged("hold on SYS_FAN1 ended: a temperature reached 100 °C"), 1, "{source}");
            // The curve follows an average and has not seen it: full duty all the same, and the
            // renewals of a sender that did not notice change nothing until it is over.
            assert!(run.daemon.commands[2].applied_duty.unwrap() < 60, "{source}: {:?}", run.daemon.commands[2]);
            for temp in [100.0, 97.0, 90.0] {
                heat(run.board(), temp);
                for _ in 0..3 {
                    hold(&mut run, 2, Some(20));
                    let status = run.tick();
                    assert_eq!((held(&status), after_hold(&status)), (vec![], vec![2]), "{source} at {temp}");
                    assert_eq!(run.daemon.last_raw[2], Some(255), "{source} at {temp}");
                    assert_eq!(status.message(), "No hold now: a temperature reached 100 °C and is not below 90 °C yet.");
                }
            }
            heat(run.board(), 89.9);
            assert_eq!(after_hold(&run.tick()), NO_HEADERS, "{source}: over");
            assert_ne!(run.daemon.last_raw[2], Some(255), "{source}: back on its curve");
            hold(&mut run, 2, Some(20));
            assert_eq!(held(&run.tick()), [2], "{source}: and holds are taken again");
            LOGGED.with_borrow_mut(Vec::clear);
        }
        // Without a hold the engine's own rules apply, also while paused, and none is taken
        // until it is over.
        for paused in [false, true] {
            let (mut run, _) = steady();
            if paused { run.daemon.request(Request::Pause, run.now()); }
            run.board().cpu = Some(100.0);
            run.tick();
            if paused { run.daemon.request(Request::Resume, run.now()); }
            for temp in [100.0, 95.0, 90.0] {
                run.board().cpu = Some(temp);
                run.tick();
                hold(&mut run, 2, Some(20));
                let status = run.tick();
                assert_eq!((held(&status), after_hold(&status)), (vec![], vec![]), "at {temp}, paused: {paused}");
            }
            run.board().cpu = Some(89.0);
            run.tick();
            hold(&mut run, 2, Some(20));
            assert_eq!(held(&run.tick()), [2], "paused: {paused}");
        }
    }

    #[test]
    fn a_restart_that_meets_an_overheat_lasts_until_that_is_over() {
        for cpu_hot in [true, false] {
            let set = |run: &mut Run, temp| {
                if cpu_hot { run.board().cpu = Some(temp); } else { run.board().gpu = Some(temp); }
            };
            // The fan rests after its hold and restarts for two seconds when the heat comes.
            let (mut run, _) = steady();
            hold(&mut run, 2, Some(0));
            run.tick();
            run.board().stopped = 1 << 2;
            hold(&mut run, 2, None);
            assert_eq!(after_hold(&run.tick()), [2]);
            run.board().stopped = 0;
            for temp in [100.0, 100.0, 100.0, 95.0, 95.0] {
                set(&mut run, temp);
                let status = run.tick();
                assert_eq!((held(&status), after_hold(&status)), (vec![], vec![2]), "at {temp}, CPU: {cpu_hot}");
                assert_eq!(run.daemon.last_raw[2], Some(255), "at {temp}, CPU: {cpu_hot}");
                hold(&mut run, 3, Some(20)); // refused: the next tick shows none
            }
            set(&mut run, 89.0);
            assert_eq!(after_hold(&run.tick()), NO_HEADERS);

            // Cool for one reading only, before the two seconds at full duty are over.
            let (mut run, _) = steady();
            hold(&mut run, 2, Some(20));
            run.tick();
            for temp in [100.0, 89.0, 100.0, 95.0, 95.0] {
                set(&mut run, temp);
                assert_eq!(after_hold(&run.tick()), [2], "at {temp}, CPU: {cpu_hot}");
                assert_eq!(run.daemon.last_raw[2], Some(255), "at {temp}, CPU: {cpu_hot}");
            }
        }
    }

    #[test]
    fn overheat_protection_waits_for_fresh_cool_readings() {
        for cpu_hot in [true, false] {
            let (mut run, _) = steady();
            run.board().stopped = 1 << 2;
            for channel in [0, 2, 3] {
                hold(&mut run, channel, Some(20));
            }
            assert_eq!(held(&run.tick()), [0, 2, 3]);
            let set_hot = |run: &mut Run, reading| {
                if cpu_hot { run.board().cpu = reading; } else { run.board().gpu = reading; }
            };
            set_hot(&mut run, Some(100.0));
            assert_eq!(after_hold(&run.tick()), [0, 2, 3]);
            set_hot(&mut run, None);
            for _ in 0..3 {
                let status = run.tick();
                assert_eq!(held(&status), NO_HEADERS);
                assert!(run.daemon.hold_hot, "CPU was hot: {cpu_hot}");
                assert_eq!(after_hold(&status), [0, 2, 3]);
                assert!([0, 2, 3].iter().all(|&index| status.channels[index].applied_duty == 100.0));
                hold(&mut run, 0, Some(20));
                hold(&mut run, 4, Some(20));
            }
            set_hot(&mut run, Some(90.0));
            assert_eq!(after_hold(&run.tick()), [0, 2, 3]);
            run.board().stopped = 0;
            set_hot(&mut run, Some(89.0));
            let status = run.tick();
            assert_eq!(held(&status), NO_HEADERS);
            assert_eq!(after_hold(&status), NO_HEADERS);
            hold(&mut run, 0, Some(20));
            assert_eq!(held(&run.tick()), [0]);
        }
    }

    #[test]
    fn hot_headers_resume_at_full_duty_after_a_hand_back() {
        for cpu_hot in [true, false] {
            for way in ["pause", "Fan Control", "sleep"] {
                let (mut run, _) = steady();
                run.board().stopped = 1 << 2;
                for channel in [0, 2, 3] {
                    hold(&mut run, channel, Some(20));
                }
                assert_eq!(held(&run.tick()), [0, 2, 3]);
                let set_hot = |run: &mut Run, reading| {
                    if cpu_hot { run.board().cpu = Some(reading); } else { run.board().gpu = Some(reading); }
                };
                set_hot(&mut run, 100.0);
                assert_eq!(after_hold(&run.tick()), [0, 2, 3]);
                run.ops();
                let now = run.now();
                let resume = match way {
                    "pause" => { run.daemon.request(Request::Pause, now); Some(Request::Resume) }
                    "sleep" => { run.daemon.request(Request::Suspending, now); Some(Request::ResumedFromSleep) }
                    _ => { run.board().fan_control = true; None }
                };
                set_hot(&mut run, 95.0);
                assert_eq!(after_hold(&run.tick()), NO_HEADERS);
                assert_eq!(run.board().manual, 0);
                assert!(run.ops().iter().all(|op| matches!(op, Op::Restore(..))));
                run.ticks(3);
                assert!(run.ops().is_empty());
                if let Some(resume) = resume {
                    run.daemon.request(resume, run.now());
                } else {
                    run.board().fan_control = false;
                }
                for _ in 0..4 {
                    let status = run.tick();
                    assert_eq!(after_hold(&status), [0, 2, 3], "{way}, CPU was hot: {cpu_hot}");
                    assert!([0, 2, 3].iter().all(|&index| status.channels[index].applied_duty == 100.0));
                }
                run.board().stopped = 0;
                set_hot(&mut run, 89.0);
                assert_eq!(after_hold(&run.tick()), NO_HEADERS);
            }
        }
    }

    #[test]
    fn a_restart_cut_short_owes_full_duty_after_an_overheat_meanwhile() {
        for cpu_hot in [true, false] {
            for (way, turns) in [("pause", true), ("pause", false), ("Fan Control", true), ("Fan Control", false)] {
                let what = format!("{way}, turning since: {turns}, CPU: {cpu_hot}");
                let set = |run: &mut Run, temp| {
                    if cpu_hot { run.board().cpu = Some(temp); } else { run.board().gpu = Some(temp); }
                };
                // Released at 0 RPM, its two seconds at full duty have begun.
                let (mut run, curve) = steady();
                hold(&mut run, 2, Some(0));
                run.tick();
                run.board().stopped = 1 << 2;
                hold(&mut run, 2, None);
                assert_eq!(after_hold(&run.tick()), [2], "{what}");
                let now = run.now();
                if way == "pause" { run.daemon.request(Request::Pause, now); } else { run.board().fan_control = true; }
                run.tick();
                set(&mut run, 100.0);
                run.tick();
                set(&mut run, 95.0);
                assert_eq!(after_hold(&run.tick()), NO_HEADERS, "{what}: the BIOS has it");
                run.board().stopped = u16::from(!turns) << 2;
                let now = run.now();
                if way == "pause" { run.daemon.request(Request::Resume, now); } else { run.board().fan_control = false; }
                for _ in 0..6 {
                    assert_eq!(after_hold(&run.tick()), [2], "{what}");
                    assert_eq!(run.daemon.last_raw[2], Some(255), "{what}");
                }
                run.board().stopped = 0;
                set(&mut run, 89.0);
                assert_eq!(after_hold(&run.tick()), NO_HEADERS, "{what}");
                assert!(run.daemon.last_raw[2] >= Some(curve), "{what}");
            }
        }
    }

    #[test]
    fn a_fan_that_starts_slowly_keeps_its_restart_until_it_turns() {
        let stopped = || {
            let (mut run, curve) = steady();
            hold(&mut run, 2, Some(0));
            run.tick();
            run.board().stopped = 1 << 2;
            hold(&mut run, 2, None);
            (run, curve)
        };
        let restarting = |run: &mut Run| (0..60).take_while(|_| after_hold(&run.tick()) == [2]).count();
        for seconds in [1, 4, 8] {
            let (mut run, curve) = stopped();
            for second in 0..seconds {
                assert_eq!(after_hold(&run.tick()), [2], "second {second} of {seconds}");
            }
            run.board().stopped = 0;
            assert!(restarting(&mut run) <= 2, "{seconds}");
            assert_eq!(run.daemon.last_raw[2], Some(curve), "{seconds}");
        }
        // One that never turns goes back to its curve, where it raises a stall alert.
        let (mut run, curve) = stopped();
        assert!((10..=11).contains(&restarting(&mut run)));
        assert_eq!(run.daemon.last_raw[2], Some(curve));

        // Without a speed signal only the time counts: the Duration set for its start.
        for (duration_ms, ticks) in [(0, 2), (1_000, 2), (5_000, 5)] {
            let mut config = Config::example();
            (config.channels[3].start_duty, config.channels[3].start_duration_ms) = (40, duration_ms);
            let mut run = Run::with_config(config, warm());
            run.ticks(8);
            hold(&mut run, 3, Some(10));
            run.tick();
            hold(&mut run, 3, None);
            assert_eq!((0..60).take_while(|_| after_hold(&run.tick()) == [3]).count(), ticks, "{duration_ms} ms");
        }
    }

    #[test]
    fn a_hold_cut_short_owes_full_duty_after_an_overheat_even_if_it_never_slowed_the_fan() {
        for way in ["pause", "Fan Control on the tick that reads 100"] {
            for duty in [60, 100] {
                let (mut run, curve) = steady();
                hold(&mut run, 2, Some(duty));
                assert_eq!(held(&run.tick()), [2]);
                let now = run.now();
                if way == "pause" { run.daemon.request(Request::Pause, now); } else { run.board().fan_control = true; }
                run.board().cpu = Some(100.0);
                run.tick();
                run.board().cpu = Some(95.0);
                run.tick();
                let now = run.now();
                if way == "pause" { run.daemon.request(Request::Resume, now); } else { run.board().fan_control = false; }
                for _ in 0..4 {
                    assert_eq!(after_hold(&run.tick()), [2], "{way}, {duty}%");
                    assert_eq!(run.daemon.last_raw[2], Some(255), "{way}, {duty}%");
                }
                run.board().cpu = Some(60.0);
                assert_eq!(after_hold(&run.tick()), NO_HEADERS, "{way}, {duty}%");
                assert!(run.daemon.last_raw[2] >= Some(curve) && run.daemon.last_raw[2] < Some(255), "{way}, {duty}%");
            }
        }
        // Without an overheat it just has its curve again.
        let (mut run, curve) = steady();
        hold(&mut run, 2, Some(60));
        run.tick();
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        run.tick();
        run.daemon.request(Request::Resume, now);
        assert_eq!(after_hold(&run.tick()), NO_HEADERS);
        assert_eq!(run.daemon.last_raw[2], Some(curve));
    }

    #[test]
    fn a_restart_ended_by_a_removed_profile_is_still_owed() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(0));
        run.tick();
        run.board().stopped = 1 << 2;
        hold(&mut run, 2, None);
        assert_eq!(after_hold(&run.tick()), [2]);
        let mut without = Config::example();
        without.channels.retain(|channel| channel.index != 2);
        run.daemon.apply_config(Ok((without, 7, Name::default())));
        assert_eq!(after_hold(&run.tick()), NO_HEADERS);
        assert!(!run.daemon.is_taken(2));
        run.board().stopped = 0;
        run.board().cpu = Some(100.0);
        run.tick();
        run.board().cpu = Some(95.0);
        run.daemon.apply_config(Ok((Config::example(), 8, Name::default())));
        for _ in 0..4 {
            assert_eq!(after_hold(&run.tick()), [2]);
            assert_eq!(run.daemon.last_raw[2], Some(255));
        }
    }

    #[test]
    fn a_new_hold_takes_over_what_the_one_cut_short_left() {
        // Header 3 has no speed signal: it gets its restart once, after the hold that is over last.
        let (mut run, _) = steady();
        hold(&mut run, 3, Some(10));
        run.tick();
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        run.daemon.request(Request::Resume, now);
        run.daemon.mode = Mode::Controlling;
        hold(&mut run, 3, Some(60));
        assert_eq!(held(&run.tick()), [3]);
        hold(&mut run, 3, None);
        let restarting: Vec<bool> = (0..12).map(|_| after_hold(&run.tick()) == [3]).collect();
        assert_eq!(restarting.iter().filter(|on| **on).count(), 2, "{restarting:?}");
    }

    #[test]
    fn a_fan_the_bios_cannot_take_back_is_not_left_at_the_duty_of_its_hold() {
        for way in ["pause", "Fan Control", "sleep"] {
            let (mut run, _) = steady();
            hold(&mut run, 2, Some(0));
            hold(&mut run, 4, Some(80));
            run.tick();
            run.ops();
            run.board().fail_restores = true;
            let now = run.now();
            match way {
                "pause" => run.daemon.request(Request::Pause, now),
                "sleep" => run.daemon.request(Request::Suspending, now),
                _ => run.board().fan_control = true,
            }
            run.ticks(8);
            let writes: Vec<Op> = run.ops().into_iter().filter(|op| matches!(op, Op::Write(..))).collect();
            if way == "pause" {
                // Also the one its hold had not slowed: its curve may ask for more by now.
                assert!([2, 4].iter().all(|index| writes.contains(&Op::Write(*index, 255))), "{writes:?}");
                assert!(writes.iter().all(|op| matches!(op, Op::Write(2 | 4, 255))), "{writes:?}");
            } else {
                assert!(writes.is_empty(), "{way}: Fan Control has the fans, or the PC goes to sleep: {writes:?}");
            }
            run.board().fail_restores = false;
            run.ticks(6);
            assert_eq!(run.board().manual, 0, "{way}: given back as soon as that works");
        }
    }

    #[test]
    fn a_hold_that_ends_as_its_header_loses_the_profile_is_still_owed() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(0));
        run.tick();
        let mut without = Config::example();
        without.channels.retain(|channel| channel.index != 2);
        run.daemon.apply_config(Ok((without, 7, Name::default())));
        hold(&mut run, 2, None);
        run.board().fail_restores = true;
        run.ops();
        run.tick();
        assert_eq!(writes(&mut run, 2), [255], "it cannot be given back");
    }

    #[test]
    fn identify_does_not_keep_the_hold_of_a_header_without_a_profile() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(0));
        run.tick();
        let mut without = Config::example();
        without.channels.retain(|channel| channel.index != 2);
        run.daemon.apply_config(Ok((without, 7, Name::default())));
        let now = run.now();
        run.daemon.request(Request::Identify(2), now);
        hold(&mut run, 2, None);
        run.tick();
        assert_eq!(run.daemon.last_raw[2], Some(255), "identify runs");
        assert!(!run.daemon.hold_due(run.now()), "nothing is left to end");
        // The fan is still owed its full speed when it cannot be given back.
        run.board().fail_restores = true;
        run.ops();
        run.ticks(8);
        let raws = writes(&mut run, 2);
        assert!(!raws.is_empty() && raws.iter().all(|raw| *raw == 255), "{raws:?}");
    }

    #[test]
    fn a_missing_reading_does_not_pass_for_a_fan_that_turns() {
        let (mut run, curve) = steady();
        hold(&mut run, 2, Some(0));
        run.tick();
        run.board().stopped = 1 << 2;
        hold(&mut run, 2, None);
        run.tick();
        run.board().busy = true;
        for _ in 0..4 {
            assert_eq!(after_hold(&run.tick()), [2]);
            assert_eq!(run.daemon.last_raw[2], Some(255));
        }
        (run.board().busy, run.board().stopped) = (false, 0);
        run.ticks(2);
        assert_eq!(run.daemon.last_raw[2], Some(curve));
    }

    #[test]
    fn a_fan_taken_from_the_bios_gets_its_start() {
        // Without a speed signal nothing would notice that the BIOS or Fan Control stopped it.
        for way in ["pause", "Fan Control"] {
            let mut run = Run::with_config(with_start(3), warm());
            run.ticks(10);
            let now = run.now();
            if way == "pause" { run.daemon.request(Request::Pause, now); } else { run.board().fan_control = true; }
            run.ticks(5);
            writes(&mut run, 3);
            let now = run.now();
            if way == "pause" { run.daemon.request(Request::Resume, now); } else { run.board().fan_control = false; }
            run.ticks(5);
            assert_eq!(writes(&mut run, 3), [percent_to_raw(40), percent_to_raw(30)], "{way}");
        }
    }

    #[test]
    fn a_failed_first_command_above_start_leaves_the_start_to_be_given() {
        let mut config = with_start(3);
        let profile = config.profile_for(&config.channels[3]).unwrap().to_owned();
        let profile = config.profiles.iter_mut().find(|p| p.name == profile).unwrap();
        (profile.curve, profile.sensor) = (fanctl_core::config::Curve::Linear, "cpu_package".into());
        profile.speed_profile = vec![(40.0, 30), (80.0, 70)];
        profile.function = Default::default();
        let mut run = Run::with_config(config, warm());
        (run.board().cpu, run.board().fail_writes) = (Some(80.0), true);
        run.tick();
        (run.board().cpu, run.board().fail_writes) = (Some(40.0), false);
        run.secs += 4;
        run.tick();
        assert_eq!(writes(&mut run, 3), [percent_to_raw(40)]);
    }

    #[test]
    fn a_fan_on_its_way_to_zero_is_not_started_again() {
        for (min_duty, starts) in [(0, false), (20, true)] {
            let mut run = Run::with_config(on_trigger(min_duty, 40, 1), warm());
            run.board().cpu = Some(60.0);
            run.ticks(20);
            run.board().cpu = Some(40.0);
            run.ticks(14);
            writes(&mut run, 2);
            // It stands still while the steps go on down.
            run.board().stopped = 1 << 2;
            run.ticks(25);
            assert_eq!(writes(&mut run, 2).contains(&percent_to_raw(40)), starts, "Minimum {min_duty}");
        }
    }

    #[test]
    fn short_spells_of_a_zero_target_do_not_keep_a_stalled_fan_from_its_start() {
        // Three polls at 25%, then two on the way to 0% that never get there.
        let mut run = Run::with_config(on_trigger(0, 25, 5), warm());
        let polls = |run: &mut Run, count| for _ in 0..count {
            run.board().cpu = Some(if run.secs % 5 < 3 { 60.0 } else { 40.0 });
            run.tick();
        };
        polls(&mut run, 20);
        run.board().stopped = 1 << 2;
        writes(&mut run, 2);
        polls(&mut run, 15);
        let raws = writes(&mut run, 2);
        assert!(!raws.contains(&0) && raws.contains(&percent_to_raw(40)), "{raws:?}");
    }

    #[test]
    fn a_start_due_as_the_curve_turns_to_zero_is_not_given() {
        for falls_after in 0..12 {
            let mut run = Run::with_config(on_trigger(0, 25, 1), warm());
            run.board().cpu = Some(60.0);
            run.ticks(20);
            run.board().stopped = 1 << 2;
            run.ticks(falls_after);
            run.board().cpu = Some(40.0);
            writes(&mut run, 2);
            run.ticks(30);
            let raws = writes(&mut run, 2);
            assert!(raws.last() == Some(&0) && !raws.contains(&percent_to_raw(40)), "after {falls_after}: {raws:?}");
        }
    }

    #[test]
    fn a_start_that_had_to_wait_is_not_followed_by_another_at_once() {
        // The curve turns to 0% just after the Start is due and back before it gets there.
        for falls_after in 0..12 {
            let mut run = Run::with_config(on_trigger(0, 35, 1), warm());
            run.board().cpu = Some(60.0);
            run.ticks(20);
            run.board().stopped = 1 << 2;
            run.ticks(falls_after);
            run.board().cpu = Some(40.0);
            run.ticks(29);
            run.board().cpu = Some(60.0);
            writes(&mut run, 2);
            let given: Vec<usize> = (0..70).filter(|_| { run.tick(); writes(&mut run, 2).contains(&percent_to_raw(40)) }).collect();
            assert!((2..=3).contains(&given.len()), "after {falls_after}: {given:?}");
            assert!(given.windows(2).all(|pair| pair[1] - pair[0] >= 30), "after {falls_after}: {given:?}");
        }
    }

    /// [`with_start`] on header 2, under a Trigger that asks for 0% below 45 °C and `high` from
    /// 55 °C, and falls by `down` points a poll. Every header has the Minimum `min_duty`.
    fn on_trigger(min_duty: u8, high: u8, down: u8) -> Config {
        let mut config = with_start(2);
        for channel in &mut config.channels { channel.min_duty = min_duty; }
        let profile = config.profile_for(&config.channels[2]).unwrap().to_owned();
        let profile = config.profiles.iter_mut().find(|p| p.name == profile).unwrap();
        (profile.curve, profile.sensor) = (fanctl_core::config::Curve::Trigger { response: 0, response_down: None }, "cpu_package".into());
        profile.speed_profile = vec![(45.0, 0), (55.0, high)];
        profile.function = Default::default();
        (profile.function.step_size_min_decreasing, profile.function.step_size_max_decreasing) = (1, down);
        config
    }

    /// The example with a Start of 40% for two seconds on a header.
    fn with_start(channel: usize) -> Config {
        let mut config = Config::example();
        (config.channels[channel].start_duty, config.channels[channel].start_duration_ms) = (40, 2_000);
        config
    }

    fn writes(run: &mut Run, channel: usize) -> Vec<u8> {
        run.ops().into_iter().filter_map(|op| match op { Op::Write(index, raw) if index == channel => Some(raw), _ => None }).collect()
    }

    #[test]
    fn a_driven_fan_that_stands_still_gets_its_start_again() {
        let (start, curve) = (percent_to_raw(40), percent_to_raw(30));
        let mut run = Run::with_config(with_start(2), warm());
        run.ticks(20);
        writes(&mut run, 2);
        run.ticks(20);
        assert_eq!(writes(&mut run, 2), [0; 0], "it turns");
        run.board().stopped = 1 << 2;
        run.ticks(8);
        assert_eq!(writes(&mut run, 2), [start]);
        run.board().stopped = 0;
        run.ticks(20);
        assert_eq!(writes(&mut run, 2), [curve], "its curve again once it turns");
        // One that never turns gets it twice a minute at most, and never less than its curve asks.
        run.board().stopped = 1 << 2;
        run.ticks(120);
        let raws = writes(&mut run, 2);
        assert!((3..=5).contains(&raws.iter().filter(|raw| **raw == start).count()), "{raws:?}");
        assert!(raws.iter().all(|raw| *raw >= curve), "{raws:?}");
        assert_eq!(run.daemon.block.channels[2].stalled, 1, "and still raises its alert");

        // Nothing to go by, nothing to give, or stopped on purpose.
        let mut off = with_start(2);
        off.profiles[2].speed_profile = vec![(20.0, 0), (60.0, 0), (95.0, 100)];
        for channel in &mut off.channels { channel.min_duty = 0; }
        for (what, channel, config) in [("no Start", 2, Config::example()), ("no speed signal", 3, with_start(3)), ("its curve wants 0%", 2, off)] {
            let mut run = Run::with_config(config, warm());
            run.ticks(20);
            run.board().stopped = 1 << channel;
            writes(&mut run, channel);
            run.ticks(60);
            assert_eq!(writes(&mut run, channel), [0; 0], "{what}");
        }
        // Under a hold it may be stopped on purpose, and the hold's duty is the one asked for.
        let mut run = Run::with_config(with_start(2), warm());
        run.ticks(20);
        run.board().stopped = 1 << 2;
        writes(&mut run, 2);
        for _ in 0..30 {
            hold(&mut run, 2, Some(35));
            run.tick();
        }
        assert_eq!(writes(&mut run, 2), [percent_to_raw(35)]);
    }

    #[test]
    fn measured_settings_applied_as_a_fan_stalls_still_start_it() {
        // Whenever it stops around the change, the reading before it may still show it turning.
        for stops_at in 0..6 {
            let mut run = Run::new(warm());
            run.ticks(20);
            writes(&mut run, 2);
            for tick in 0..14 {
                if tick == stops_at { run.board().stopped = 1 << 2; }
                if tick == 3 { run.daemon.apply_config(Ok((with_start(2), 7, Name::default()))); }
                run.tick();
            }
            assert!(writes(&mut run, 2).contains(&percent_to_raw(40)), "stopped at {stops_at}");
        }
    }

    #[test]
    fn a_failed_starting_write_leaves_the_start_to_be_given() {
        // Header 3 has no speed signal, so nothing would notice. The next poll comes after the
        // two seconds of the Start.
        let mut run = Run::with_config(with_start(3), warm());
        run.board().fail_writes = true;
        run.tick();
        run.board().fail_writes = false;
        writes(&mut run, 3);
        run.secs += 4;
        run.tick();
        assert_eq!(writes(&mut run, 3), [percent_to_raw(40)]);
        run.secs += 4;
        run.tick();
        assert_eq!(writes(&mut run, 3), [percent_to_raw(30)]);
    }
    #[test]
    fn the_first_gpu_reading_counts_even_during_engine_recovery() {
        let mut run = Run::new(Fake { gpu: None, ..warm() });
        run.ticks(5);
        run.board().gpu = Some(55.0);
        run.tick();
        assert!(run.daemon.engine.source_missing(1), "one sample does not end sensor recovery");
        run.board().gpu = None;
        hold(&mut run, 0, Some(20));
        let status = run.tick();
        assert_eq!(held(&status), NO_HEADERS);
        assert_eq!(status.message(), "No hold now: a temperature reading is missing.");
    }

    #[test]
    fn a_restart_counts_from_the_successful_write_after_a_slow_failure() {
        let (mut run, curve) = steady();
        hold(&mut run, 0, Some(20));
        hold(&mut run, 2, Some(0));
        run.tick();
        run.ops();
        hold(&mut run, 0, None);
        hold(&mut run, 2, None);
        run.board().stopped = 1 << 2;
        run.board().slow_failed_write = Some(0);
        assert_eq!(after_hold(&run.tick()), [2]);
        assert!(run.ops().contains(&Op::Write(2, 255)));
        let written_at = run.now() + run.board().write_elapsed;
        assert!(!run.daemon.hold_due(written_at + HOLD_RESTART - Duration::from_millis(1)));
        assert!(run.daemon.hold_due(written_at + HOLD_RESTART));
        run.board().slow_failed_write = None;
        run.board().stopped = 0;
        run.secs += 4;
        assert_eq!(after_hold(&run.tick()), NO_HEADERS);
        assert!(run.ops().contains(&Op::Write(2, curve)));
    }

    #[test]
    fn a_curve_of_its_own_sensor_at_the_limit_ends_its_hold() {
        use fanctl_core::config::{CustomSensor, SensorKind};
        let mut config = Config::example();
        config.sensors.push(CustomSensor { name: "Water".into(), kind: SensorKind::File { slot: 1 } });
        config.profiles[2].sensor = "Water".into();
        let mut run = Run::with_config(config, warm());
        let water = |run: &mut Run, temp: f32| {
            let mut files = [None; 16];
            files[0] = Some(temp);
            run.daemon.set_files(files);
            hold(run, 0, Some(60));
            hold(run, 2, Some(20));
            run.tick()
        };
        water(&mut run, 40.0);
        assert_eq!(held(&water(&mut run, 99.9)), [0, 2]);
        let status = water(&mut run, 100.0);
        assert_eq!((held(&status), after_hold(&status)), (vec![0], vec![2]), "only the fan that cools it");
        assert_eq!(run.daemon.last_raw[2], Some(255));
        for _ in 0..4 {
            assert_eq!(after_hold(&water(&mut run, 100.0)), [2]);
        }
        assert_eq!(held(&water(&mut run, 95.0)), [0], "back on its curve first");
        assert_eq!(held(&water(&mut run, 95.0)), [0, 2]);
    }

    #[test]
    fn a_stopped_fan_is_not_held_again_while_a_reading_is_missing() {
        // The CPU fan's own curve is healthy without the GPU, so only the hold's rule counts.
        let (mut run, _) = steady();
        hold(&mut run, 0, Some(0));
        run.tick();
        run.board().stopped = 1;
        run.board().gpu = None;
        for _ in 0..3 {
            hold(&mut run, 0, Some(0));
            run.tick();
        }
        run.ops();
        for tick in 0..20 {
            hold(&mut run, 0, Some(0));
            let status = run.tick();
            assert_eq!(held(&status), NO_HEADERS, "tick {tick}");
            assert!(run.daemon.last_raw[0].unwrap() > 0, "tick {tick}");
        }
        assert_eq!(run.ops().first(), Some(&Op::Write(0, 255)), "restarted");
        run.board().gpu = Some(45.0);
        run.ticks(5);
        hold(&mut run, 0, Some(20));
        assert_eq!(held(&run.tick()), [0], "with every reading back");
    }

    #[test]
    fn only_a_control_tick_gives_a_fan_to_a_hold() {
        for (cpu, then) in [(50.0, percent_to_raw(0)), (100.0, 255)] {
            let mut config = Config::example();
            config.poll_interval_ms = 5000;
            let mut run = Run::with_config(config, warm());
            run.tick();
            run.ops();
            let now = run.now();
            run.daemon.request(Request::Identify(2), now);
            hold(&mut run, 2, Some(0));
            // Identify ends between two control ticks, which are the ones that read a temperature.
            for half_second in 1..=12 {
                run.daemon.identify_tick(now + Duration::from_millis(500 * half_second), 0);
            }
            assert!(run.daemon.identify.is_none());
            assert_eq!(run.ops(), vec![Op::Write(2, 255)], "still at full duty");
            run.secs += 6;
            hold(&mut run, 2, Some(0));
            run.board().cpu = Some(cpu);
            run.tick();
            assert_eq!(run.daemon.last_raw[2], Some(then), "at {cpu} °C");
        }
    }

    #[test]
    fn a_restart_counts_from_the_first_write_that_succeeds() {
        for rollback_fails in [false, true] {
            let (mut run, curve) = steady();
            hold(&mut run, 2, Some(0));
            run.tick();
            run.board().stopped = 1 << 2;
            hold(&mut run, 2, None);
            (run.board().fail_writes, run.board().fail_restores) = (true, rollback_fails);
            run.ops();
            for _ in 0..6 {
                assert_eq!(after_hold(&run.tick()), [2], "rollback fails: {rollback_fails}");
            }
            (run.board().fail_writes, run.board().fail_restores) = (false, false);
            run.ops();
            run.tick();
            run.board().stopped = 0;
            run.ticks(2);
            let writes: Vec<Op> = run.ops().into_iter().filter(|op| matches!(op, Op::Write(2, _))).collect();
            assert_eq!(writes, [Op::Write(2, 255), Op::Write(2, curve)], "rollback fails: {rollback_fails}");
        }
    }

    #[test]
    fn a_fan_that_still_rests_after_a_break_is_restarted() {
        for (rests, first) in [(true, 255), (false, percent_to_raw(30))] {
            let (mut run, curve) = steady();
            hold(&mut run, 2, Some(0));
            run.tick();
            run.board().stopped = 1 << 2;
            let now = run.now();
            run.daemon.request(Request::Pause, now);
            run.daemon.request(Request::Resume, now);
            run.board().stopped = u16::from(rests) << 2;
            run.ops();
            run.tick();
            let writes = |run: &mut Run| run.ops().into_iter().filter(|op| matches!(op, Op::Write(2, _))).collect::<Vec<_>>();
            assert_eq!(writes(&mut run), [Op::Write(2, first)], "rests: {rests}");
            run.board().stopped = 0;
            run.ticks(3);
            assert_eq!(run.daemon.last_raw[2], Some(curve));
            assert_eq!(after_hold(&run.tick()), NO_HEADERS);
        }
    }

    #[test]
    fn a_hold_is_over_on_time_between_slow_polls() {
        let mut config = Config::example();
        config.poll_interval_ms = 5000;
        let mut run = Run::with_config(config, warm());
        run.tick();
        hold(&mut run, 2, Some(0));
        let asked = run.now();
        run.tick();
        run.board().stopped = 1 << 2;
        let at = |seconds: u64| asked + Duration::from_secs(seconds);
        let due = |run: &Run, seconds: u64| run.daemon.hold_due(at(seconds));
        assert!(!due(&run, 9) && due(&run, 10), "its lease");
        run.daemon.tick(at(10), 0, None);
        assert_eq!(run.daemon.last_raw[2], Some(255));
        assert!(!due(&run, 11) && due(&run, 12), "its restart");
        run.daemon.tick(at(12), 0, None);
        assert_eq!(run.daemon.last_raw[2], Some(255), "still at 0 RPM");
        assert!(!due(&run, 12) && due(&run, 13), "looked at again a second later, not at every message");
        run.board().stopped = 0;
        run.daemon.tick(at(13), 0, None);
        assert_eq!(run.daemon.last_raw[2], Some(percent_to_raw(30)));
        assert!(!due(&run, 60), "nothing left to end");
        run.daemon.request(Request::Hold(2, Some(50)), at(13));
        run.daemon.tick(at(15), 0, None);
        assert!(!due(&run, 15));
        run.daemon.request(Request::Hold(2, None), at(15));
        assert!(due(&run, 15), "ended by its sender");
        // Full duty after a temperature has no time of its own: it must not tick without end.
        run.daemon.request(Request::Hold(2, Some(50)), at(15));
        run.board().cpu = Some(100.0);
        run.daemon.tick(at(20), 0, None);
        assert_eq!(run.daemon.last_raw[2], Some(255));
        assert!(!due(&run, 60));
        run.daemon.request(Request::Pause, at(21));
        assert!(!due(&run, 60));
    }

    #[test]
    fn a_suspended_engine_shows_no_hold() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(60));
        run.tick();
        let now = run.now();
        run.daemon.request(Request::Suspending, now);
        let status = run.tick();
        assert_eq!(held(&status), NO_HEADERS);
        assert!(status.channels.iter().all(|channel| channel.identify == 0 && channel.applied_duty.is_nan() && channel.rpm_valid == 0));
    }

    #[test]
    fn a_fan_stopped_under_a_hold_restarts_at_full_duty_before_its_curve() {
        let (mut run, curve) = steady();
        hold(&mut run, 2, Some(0));
        run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, 0)]);
        run.board().stopped = 1 << 2;
        hold(&mut run, 2, None);
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, 255)]);
        assert_eq!((held(&status), after_hold(&status)), (vec![], vec![2]), "no hold any more, and not on its curve yet");
        assert_eq!(logged("hold on SYS_FAN1 ended: ended by its sender; restarting the fan at full duty"), 1);
        assert_eq!(after_hold(&run.tick()), [2]);
        assert_eq!(run.ops(), vec![]);
        run.board().stopped = 0;
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, curve)]);
        assert_eq!((held(&status), after_hold(&status)), (vec![], vec![]));

        // A lease that runs out restarts it the same way, and a new hold takes it from there.
        hold(&mut run, 2, Some(0));
        run.board().stopped = 1 << 2;
        run.ticks(usize::from(HOLD_SECONDS));
        assert_eq!(run.ops(), vec![Op::Write(2, 0), Op::Write(2, 255)]);
        hold(&mut run, 2, Some(40));
        assert_eq!(held(&run.tick()), [2]);
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(40))]);

        // A fan found stopped restarts even when its hold never slowed it.
        let (mut run, _) = steady();
        run.board().stopped = 1 << 4;
        hold(&mut run, 4, Some(60));
        run.tick();
        hold(&mut run, 4, None);
        run.tick();
        assert_eq!(run.ops(), vec![Op::Write(4, percent_to_raw(60)), Op::Write(4, 255)]);
    }

    #[test]
    fn a_fan_its_curve_wants_stopped_is_not_restarted() {
        let mut config = Config::example();
        config.profiles[2].speed_profile = vec![(20.0, 0), (60.0, 0), (95.0, 100)];
        for channel in &mut config.channels {
            channel.min_duty = 0;
        }
        let mut run = Run::with_config(config, warm());
        run.board().stopped = 1 << 2;
        run.tick();
        assert_eq!(run.daemon.last_raw[2], Some(0));
        run.ops();
        hold(&mut run, 2, Some(40));
        run.tick();
        hold(&mut run, 2, None);
        assert_eq!(held(&run.tick()), NO_HEADERS);
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(40)), Op::Write(2, 0)]);
    }

    #[test]
    fn without_a_speed_reading_a_fan_restarts_only_after_a_hold_that_may_have_stopped_it() {
        // The example's header 3 has no tach: the fake's 900 RPM there is not a reading.
        let (mut run, curve) = steady();
        hold(&mut run, 3, Some(60));
        run.tick();
        hold(&mut run, 3, None);
        assert_eq!(held(&run.tick()), NO_HEADERS);
        assert_eq!(run.ops(), vec![Op::Write(3, percent_to_raw(60)), Op::Write(3, curve)], "never below its curve");
        // Once below what it had before, it stays unsure however the hold goes on.
        for duty in [60, 10, 60] {
            hold(&mut run, 3, Some(duty));
            run.tick();
        }
        run.ops();
        hold(&mut run, 3, None);
        assert_eq!(after_hold(&run.tick()), [3]);
        assert_eq!(run.ops(), vec![Op::Write(3, 255)]);
        run.ticks(2);
        assert_eq!(run.ops(), vec![Op::Write(3, curve)]);

        // A header with a tach and no reading this tick is treated the same way.
        hold(&mut run, 2, Some(10));
        run.tick();
        run.ops();
        run.board().busy = true;
        hold(&mut run, 2, None);
        run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, 255)]);
    }

    #[test]
    fn a_held_fan_raises_no_stall_alert_until_its_curve_has_it_again() {
        let mut run = Run::new(warm());
        run.ticks(20);
        run.board().stopped = 1 << 2;
        for _ in 0..20 {
            hold(&mut run, 2, Some(40));
            assert_eq!(run.tick().channels[2].stalled, 0);
        }
        assert!(run.daemon.take_stall_alerts().iter().all(Option::is_none));
        // The hold over and the fan still at 0 RPM on its curve: now it is a stall.
        hold(&mut run, 2, None);
        run.ticks(4);
        assert_eq!(run.tick().channels[2].stalled, 0, "restart and timer start over");
        run.ticks(10);
        assert_eq!(run.tick().channels[2].stalled, 1);
        assert!(run.daemon.take_stall_alerts()[2].is_some());
    }

    #[test]
    fn a_pump_and_a_fan_at_full_duty_stay_watched_under_a_hold() {
        for (channel, duty, title) in [(1, 50, "The pump has stopped"), (1, 0, "The pump has stopped"), (2, 100, "A fan has stalled")] {
            let mut run = Run::new(warm());
            run.ticks(20);
            for _ in 0..20 {
                hold(&mut run, channel, Some(duty));
                assert_eq!(run.tick().channels[channel].stalled, 0, "it turns");
            }
            run.board().stopped = 1 << channel;
            for _ in 0..12 {
                hold(&mut run, channel, Some(duty));
                run.tick();
            }
            assert!(run.daemon.block.channels[channel].held(), "still held");
            assert_eq!(run.daemon.block.channels[channel].stalled, 1, "{channel} at {duty}%");
            assert_eq!(run.daemon.take_stall_alerts()[channel].as_ref().map(StallAlert::title), Some(title));
        }
    }

    #[test]
    fn identify_runs_over_a_hold_and_the_hold_takes_the_header_back() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(60));
        run.tick();
        run.ops();
        let now = run.now();
        run.daemon.request(Request::Identify(2), now);
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Write(2, 255)]);
        assert_eq!((status.channels[2].identify_seconds(), status.channels[2].held()), (5, true));
        for _ in 0..5 {
            hold(&mut run, 2, Some(60));
            run.tick();
        }
        assert_eq!(run.ops(), vec![Op::Write(2, percent_to_raw(60))]);
        let status = run.tick();
        assert_eq!((status.channels[2].identify_seconds(), status.channels[2].held()), (0, true));
    }

    #[test]
    fn a_hold_outlasts_a_reload_unless_its_header_loses_the_profile() {
        let (mut run, _) = steady();
        hold(&mut run, 2, Some(60));
        hold(&mut run, 4, Some(60));
        run.tick();
        run.ops();
        let mut config = Config::example();
        config.channels.retain(|channel| channel.index != 4);
        config.profiles[2].speed_profile[0].1 = 35;
        run.daemon.apply_config(Ok((config, 7, Name::default())));
        let status = run.tick();
        assert_eq!(held(&status), [2]);
        assert!(run.daemon.held[4].is_none());
        // Header 3 follows the edited curve; header 2, on the same curve, keeps its held duty.
        assert_eq!(run.ops(), vec![Op::Write(3, percent_to_raw(35)), Op::Restore(4, 132)]);
        assert_eq!(run.daemon.last_raw[2], Some(percent_to_raw(60)));
        // With the BIOS again: a renewal is refused and takes nothing.
        hold(&mut run, 4, Some(60));
        assert_eq!(held(&run.tick()), [2]);
        assert_eq!(run.ops(), vec![]);
        assert!(!run.daemon.is_taken(4));
    }

    #[test]
    fn removing_a_profile_gives_that_header_back() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let mut config = Config::example();
        config.channels.retain(|channel| channel.index != 4);
        run.daemon.apply_config(Ok((config, 7, Name::default())));
        let status = run.tick();
        assert_eq!(run.ops(), vec![Op::Restore(4, 132)]);
        assert_eq!(status.config_mtime, 7);
        assert!(!run.daemon.is_taken(4));
    }

    #[test]
    fn the_published_revision_names_the_selected_configuration() {
        let mut run = Run::new(warm());
        let revision = Config::example().revision();
        run.daemon.apply_config(Ok((Config::example(), 7, Name::default())));
        assert_eq!(run.tick().config_revision, named_revision(revision, "Default"));
        let night = Name::parse("Night").unwrap();
        run.daemon.apply_config(Ok((Config::example(), 7, night)));
        assert_eq!(run.tick().config_revision, named_revision(revision, "Night"));
    }

    #[test]
    fn repairing_a_startup_config_during_suspend_cannot_acquire_a_header() {
        let mut run = Run::new(warm());
        run.daemon.mode = Mode::AwaitingConfig;
        run.daemon.request(Request::Suspending, run.now());
        run.daemon.apply_config(Ok((Config::example(), 7, Name::default())));
        run.tick();
        assert!(run.ops().is_empty());
        run.daemon.request(Request::ResumedFromSleep, run.now());
        run.tick();
        assert!(run.daemon.is_taken(0));
    }

    #[test]
    fn startup_refusal_blocks_identify_and_resume_until_valid_config_arrives() {
        let now = Instant::now();
        let board = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let mut daemon = Daemon::new(warm(), &board, Config::example(), 0, Some("broken file".into()), now, quiet);
        daemon.request(Request::Resume, now);
        daemon.request(Request::Identify(2), now);
        let block = daemon.tick(now, 0, None);
        assert_eq!(block.state(), EngineState::Failed);
        assert!(block.message().contains("broken file"));
        assert!(daemon.board.ops.is_empty());
        daemon.apply_config(Ok((Config::example(), 7, Name::default())));
        daemon.tick(now, 0, None);
        assert!(daemon.is_taken(0));
        daemon.request(Request::Identify(6), now);
        daemon.apply_config(Ok((Config::example(), 8, Name::default())));
        daemon.tick(now, 0, None);
        assert!(!daemon.is_taken(6));
    }

    #[test]
    fn an_incomplete_standard_reload_keeps_the_taken_fan_responsive() {
        let mut run = Run::new(warm());
        let initial = run.tick().channels[0].applied_duty;
        let mut broken = Config::example();
        let fanctl_core::config::FunctionKind::Standard { response_delay, .. } = &mut broken.profiles[0].function.kind else {
            panic!("expected Standard");
        };
        *response_delay = None;
        let load = Config::from_toml_for_board(&broken.to_toml(), Some(TEST_BOARD)).map(|cfg| (cfg, 99, Name::default()));
        run.daemon.apply_config(load);
        assert!(run.tick().message().contains("response_delay"));
        run.board().cpu = Some(95.0);
        run.ticks(60);
        assert!(run.daemon.is_taken(0));
        assert!(run.tick().channels[0].applied_duty > initial);
    }

    #[test]
    fn a_refused_config_keeps_control_and_says_why() {
        let mut run = Run::new(warm());
        run.tick();
        run.daemon.apply_config(Err("line 3: expected a number".into()));
        let status = run.tick();
        assert_eq!(status.state(), EngineState::ConfigError);
        assert!(status.message().contains("line 3"));
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        run.daemon.apply_config(Ok((Config::example(), 9, Name::default())));
        assert_eq!(run.tick().state(), EngineState::Running);
    }

    #[test]
    fn one_panicking_restore_does_not_skip_other_headers() {
        let mut run = Run::new(warm());
        run.tick();
        run.board().panic_restoring = Some(0);
        let block = *run.daemon.shutdown("test");
        assert_eq!(run.board().manual, 1);
        assert_eq!(block.channels[0].manual, 1);
        assert!(block.message().contains("could not be given back"));
    }

    /// A log that panics on a failed hand-back: a panic out of `shutdown` itself, after its
    /// per-header catch, with the taken headers still manual and recorded.
    fn panics_on_failed_hand_back(line: &str) {
        quiet(line);
        assert!(!line.contains("back to the BIOS failed"), "injected panic in the hand-back at exit");
    }

    /// Five headers taken and recorded, every restore failing, and a log that panics then.
    fn panicking_stop(fake: Fake) -> Run {
        let mut run = Run::new(fake);
        run.tick();
        run.ops();
        assert_eq!(run.board().recorded, 0b1_1111);
        run.board().fail_restores = true;
        run.daemon.log = panics_on_failed_hand_back;
        run
    }

    #[test]
    fn a_stop_without_a_panic_is_clean() {
        let mut run = Run::new(warm());
        run.tick();
        let (outcome, block) = run.daemon.stop("stop event");
        assert_eq!(outcome, StopOutcome::Clean);
        assert_eq!(block.state(), EngineState::Stopped);
        assert_eq!(run.board().recorded, 0);
    }

    #[test]
    fn a_panicked_hand_back_is_retried_from_the_record_with_confirmed_readback() {
        let mut run = panicking_stop(warm());
        let (outcome, block) = run.daemon.stop("Windows is ending the session");
        assert_eq!(outcome, StopOutcome::PanicRecovered);
        assert_eq!(logged("the hand-back at exit panicked (Windows is ending the session)"), 1);
        assert_eq!(run.ops(), CONTROLLED.iter().map(|&index| Op::Release(index)).collect::<Vec<_>>());
        assert_eq!(run.board().recorded, 0, "every record cleared after a confirmed readback");
        assert_eq!(run.board().manual, 0);
        assert_eq!(block.state(), EngineState::Stopped);
        assert!(block.message().contains("retry confirmed every recorded header"));
        assert!(block.channels.iter().all(|channel| channel.manual == 0));
        assert!(run.daemon.saved.iter().all(Option::is_none));
    }

    #[test]
    fn a_retry_that_cannot_confirm_a_header_keeps_its_record() {
        let mut run = panicking_stop(Fake { reconcile_fails: 1 << 2, ..warm() });
        let (outcome, block) = run.daemon.stop("stop event");
        assert_eq!(outcome, StopOutcome::PanicUnconfirmed);
        assert_eq!(run.ops(), [0, 1, 3, 4].map(Op::Release));
        assert_eq!(run.board().recorded, 1 << 2, "only confirmed headers lose their record");
        assert_eq!(run.board().manual, 1 << 2);
        assert_eq!(block.channels[2].manual, 2);
        assert_eq!(block.channels.iter().filter(|channel| channel.manual != 0).count(), 1);
        assert!(block.message().contains("fanctl-poc release all"));
        assert!(run.daemon.saved[2].is_some());
    }

    #[test]
    fn a_deferred_or_panicking_retry_writes_nothing_and_keeps_every_record() {
        // Fan Control started meanwhile (the retry defers), or the retry itself panics.
        let breaks: [fn(&mut Fake); 2] = [|fake| fake.fan_control = true, |fake| fake.panic_reconciling = true];
        for break_retry in breaks {
            let mut run = panicking_stop(warm());
            break_retry(run.board());
            let (outcome, block) = run.daemon.stop("stop event");
            assert_eq!(outcome, StopOutcome::PanicUnconfirmed);
            assert_eq!(run.ops(), vec![]);
            assert_eq!(run.board().recorded, 0b1_1111);
            assert!(block.channels[..TEST_BOARD.headers.len()].iter().all(|channel| channel.manual == 2));
            assert_eq!(block.state(), EngineState::Stopped);
        }
    }

    #[test]
    fn shutdown_gives_every_fan_back() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        let status = *run.daemon.shutdown("exit from the tray");
        assert_eq!(status.state(), EngineState::Stopped);
        assert!(status.message().contains("BIOS"));
        assert_eq!(run.ops().len(), CONTROLLED.len());
        assert_eq!(run.board().manual, 0);
        // A second shutdown (the session ended, then the loop ended) has nothing left to do.
        run.daemon.shutdown("again");
        assert_eq!(run.ops(), vec![]);
    }

    #[test]
    fn pinned_temperatures_yield_to_status_and_return_after_recovery() {
        let mut run = Run::new(warm());
        run.daemon.config.tray_sensors.push(fanctl_core::config::TraySensor {
            source: fanctl_core::config::SOURCE_CPU_PACKAGE.into(),
            color: "#ffffff".into(),
        });
        let mut icons = Vec::new();
        run.tick();
        run.daemon.swap_tray_samples(&mut icons);
        assert_eq!(icons.len(), 1);
        run.daemon.config_error = Some("invalid reload".into());
        run.tick();
        run.daemon.swap_tray_samples(&mut icons);
        assert!(icons.is_empty(), "keep the configuration warning visible");
        run.daemon.config_error = None;
        run.tick();
        run.daemon.swap_tray_samples(&mut icons);
        assert_eq!(icons.len(), 1);
        run.board().fail_restores = true;
        run.daemon.request(Request::Pause, run.now());
        run.tick();
        run.daemon.swap_tray_samples(&mut icons);
        assert!(icons.is_empty(), "keep failed hand-back visible");
        assert!(run.daemon.tray_text().contains("hand-back unconfirmed"));
    }

    #[test]
    fn tray_text_follows_the_mode() {
        let mut run = Run::new(warm());
        assert_eq!(run.daemon.tray_text(), "mdfan · starting");
        run.tick();
        assert_eq!(run.daemon.tray_text(), "mdfan · CPU 50 °C · GPU 45 °C");
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        assert!(run.daemon.tray_text().contains("paused"));
    }

    #[test]
    fn a_header_that_would_not_go_back_is_retried_while_paused_and_shown() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        run.board().fail_restores = true;
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Paused);
        assert!(status.message().contains("could not be given back"), "{}", status.message());
        assert!(status.message().contains("CPU_FAN"));
        assert!(run.daemon.tray_text().contains("hand-back unconfirmed"));
        assert_eq!(logged("paused: every fan is back"), 0);
        assert!(run.daemon.is_taken(0));
        run.board().fail_restores = false;
        run.ticks(5); // the next retry
        let restored = run.ops().iter().filter(|op| matches!(op, Op::Restore(..))).count();
        assert_eq!(restored, CONTROLLED.len());
        let status = run.tick();
        assert!(status.message().starts_with("Paused: mdfan controls no fan"), "{}", status.message());
        assert!(status.message().contains("every header reads BIOS control"), "{}", status.message());
        assert!(CONTROLLED.iter().all(|&c| !run.daemon.is_taken(c)));
    }

    #[test]
    fn a_gpu_that_first_appears_after_startup_recovers_through_the_normal_profile() {
        let mut run = Run::new(Fake { cpu: Some(50.0), gpu: None, ..Fake::default() });
        run.ticks(10);
        assert_eq!(run.tick().channels[2].applied_duty, 100.0);
        run.board().gpu = Some(45.0);
        let first = run.tick().channels[2].applied_duty;
        assert!(first >= 98.0);
        run.ticks(180);
        assert!(run.tick().channels[2].applied_duty < 60.0);
    }

    #[test]
    fn a_stuck_write_is_logged_when_it_starts_and_when_it_ends_not_every_tick() {
        let mut run = Run::new(Fake { fail_writes: true, ..warm() });
        run.ticks(10);
        assert_eq!(logged("writing CPU_FAN failed"), 1);
        let status = run.tick();
        assert!(status.message().contains("failed"), "still shown in the status");
        run.board().fail_writes = false;
        run.tick();
        assert_eq!(logged("CPU_FAN works again"), 1);
        run.ticks(3);
        assert_eq!(logged("writing CPU_FAN failed"), 1);
    }

    #[test]
    fn startup_hands_back_headers_an_earlier_process_left_manual_before_any_write() {
        // Header 6 is not in the configuration; header 0 is.
        let mut run = Run::new(Fake { recorded: (1 << 6) | 1, manual: (1 << 6) | 1, ..warm() });
        assert_eq!(run.tick().state(), EngineState::Running);
        let ops = run.ops();
        assert_eq!(ops[..2], [Op::Release(0), Op::Release(6)]);
        assert!(ops[2..].iter().all(|op| !matches!(op, Op::Release(_))));
        assert_eq!(run.board().manual & (1 << 6), 0);
        assert_eq!(logged("SYS_FAN5: left manual by an earlier process"), 1);
    }

    #[test]
    fn an_unconfirmed_earlier_header_blocks_every_manual_write_and_is_never_shown_on_bios() {
        // The mode bit even reads automatic, but the hand-back could not be confirmed.
        let mut run = Run::new(Fake { recorded: 1 << 6, reconcile_fails: 1 << 6, ..warm() });
        for _ in 0..12 {
            let status = run.tick();
            assert_eq!(status.state(), EngineState::Failed);
            assert!(status.message().starts_with("Recovery needed: exit mdfan"), "{}", status.message());
            assert!(status.message().contains("Unconfirmed on BIOS control: SYS_FAN5"));
            assert!(status.message().contains("fanctl-poc release all"));
            assert_eq!(status.channels[6].manual, 2, "never reported as BIOS control");
            assert_eq!(status.channels[0].manual, 0);
        }
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        run.daemon.request(Request::Resume, now);
        run.daemon.request(Request::Identify(0), now);
        run.ticks(3);
        assert!(run.ops().is_empty(), "no manual write while recovery is needed");
        assert!(run.daemon.tray_text().contains("recovery needed"));
        assert_eq!(logged("Unconfirmed on BIOS control: SYS_FAN5"), 1);
        // Exit: still unresolved, reported as such.
        let block = *run.daemon.shutdown("test");
        assert_eq!(block.channels[6].manual, 2);
        assert!(block.message().contains("could not be given back"));
    }

    #[test]
    fn a_later_retry_that_confirms_the_header_lets_control_start() {
        let mut run = Run::new(Fake { recorded: 1 << 6, reconcile_fails: 1 << 6, ..warm() });
        run.ticks(2);
        run.board().reconcile_fails = 0;
        run.ticks(4);
        assert!(run.ops().contains(&Op::Release(6)));
        assert_eq!(run.tick().state(), EngineState::Running);
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        assert_eq!(logged("recorded headers confirmed on BIOS control"), 1);
    }

    /// Paused by the user while SYS_FAN5, recorded by an earlier process, is still unconfirmed.
    fn paused_with_recovery_pending(fake: Fake) -> Run {
        let mut run = Run::new(Fake { recorded: 1 << 6, manual: 1 << 6, ..fake });
        run.tick();
        run.daemon.request(Request::Pause, run.now());
        run.tick();
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::User));
        run
    }

    #[test]
    fn resume_during_recovery_takes_control_once_it_is_confirmed_and_not_before() {
        // The check is deferred (a busy bus), or it ran and could not confirm the header.
        let pending: [(Fake, EngineState); 2] = [
            (Fake { reconcile_bus_busy: true, ..warm() }, EngineState::Starting),
            (Fake { reconcile_fails: 1 << 6, ..warm() }, EngineState::Failed),
        ];
        for (index, (fake, state)) in pending.into_iter().enumerate() {
            let mut run = paused_with_recovery_pending(fake);
            run.daemon.request(Request::Resume, run.now());
            assert_eq!(logged("resumed"), index, "not resumed yet");
            assert!(!matches!(run.daemon.mode(), Mode::Paused(_)), "the user pause is over");
            for _ in 0..12 {
                let status = run.tick();
                assert_eq!(status.state(), state, "{}", status.message());
                assert!(status.message().contains("No manual writes until then"), "{}", status.message());
                assert!(status.channels.iter().all(|channel| channel.applied_duty.is_nan()));
                assert!(!run.daemon.tray_text().contains("CPU"), "{}", run.daemon.tray_text());
                // Nothing to identify with, and a second Resume changes nothing.
                run.daemon.request(Request::Identify(0), run.now());
                run.daemon.request(Request::Resume, run.now());
            }
            assert!(run.ops().is_empty(), "no write before recovery is confirmed");
            assert_eq!(logged("resumed"), index);
            run.board().reconcile_bus_busy = false;
            run.board().reconcile_fails = 0;
            run.ticks(5); // the next check
            let ops = run.ops();
            assert_eq!(ops.first(), Some(&Op::Release(6)), "{ops:?}");
            assert!(ops.contains(&Op::Take(0)));
            assert_eq!(run.daemon.mode(), Mode::Controlling);
            assert_eq!(run.tick().state(), EngineState::Running);
            assert_eq!(logged("resumed"), index + 1);
        }
    }

    #[test]
    fn resume_before_the_first_recovery_check_waits_for_it() {
        let mut run = Run::new(Fake { recorded: 1 << 6, manual: 1 << 6, ..warm() });
        run.daemon.request(Request::Pause, run.now());
        run.daemon.request(Request::Resume, run.now());
        assert!(run.ops().is_empty());
        assert_eq!(logged("resumed"), 0);
        run.tick();
        assert_eq!(run.ops().first(), Some(&Op::Release(6)));
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        assert_eq!(logged("resumed"), 1);
    }

    #[test]
    fn a_second_pause_while_resuming_sticks_after_recovery_is_confirmed() {
        let mut run = paused_with_recovery_pending(Fake { reconcile_bus_busy: true, ..warm() });
        run.daemon.request(Request::Resume, run.now());
        run.ticks(2);
        assert_eq!(run.daemon.mode(), Mode::Starting);
        run.daemon.request(Request::Pause, run.now());
        run.board().reconcile_bus_busy = false;
        run.ticks(12);
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::User));
        assert_eq!(run.ops(), vec![Op::Release(6)], "only the recorded header's hand-back");
        assert_eq!(logged("resumed"), 0);
        run.daemon.request(Request::Resume, run.now());
        assert_eq!(run.daemon.mode(), Mode::Controlling);
        assert_eq!(logged("resumed"), 1);
    }

    #[test]
    fn fan_control_and_sleep_while_resuming_only_postpone_control() {
        let mut run = paused_with_recovery_pending(Fake { reconcile_bus_busy: true, ..warm() });
        run.daemon.request(Request::Resume, run.now());
        run.daemon.request(Request::Suspending, run.now());
        run.board().reconcile_bus_busy = false;
        run.ticks(8);
        assert!(run.ops().is_empty(), "nothing is touched while suspended");
        run.board().reconcile_bus_busy = true;
        run.daemon.request(Request::ResumedFromSleep, run.now());
        run.ticks(6);
        assert_eq!(run.daemon.mode(), Mode::Starting, "sleep does not bring the pause back");
        run.board().fan_control = true;
        run.tick();
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::FanControl));
        run.board().reconcile_bus_busy = false;
        run.ticks(8);
        assert!(run.ops().is_empty(), "nothing is touched while Fan Control runs");
        run.board().fan_control = false;
        run.ticks(6);
        assert_eq!(run.ops().first(), Some(&Op::Release(6)));
        assert_eq!(run.daemon.mode(), Mode::Controlling);
    }

    #[test]
    fn failed_hand_backs_are_still_retried_while_resuming() {
        let mut run = Run::new(warm());
        run.tick();
        run.board().fail_restores = true;
        run.daemon.request(Request::Pause, run.now());
        // Forced: a header is only taken once recovery is clear, and it stays clear after that.
        run.daemon.recovery = Recovery::Waiting("the bus is busy".into());
        run.board().reconcile_bus_busy = true;
        run.daemon.request(Request::Resume, run.now());
        run.ops();
        run.ticks(2);
        assert!(run.daemon.is_taken(0));
        run.board().fail_restores = false;
        run.ticks(5); // the next retry
        assert_eq!(run.daemon.mode(), Mode::Starting);
        assert!(CONTROLLED.iter().all(|&channel| !run.daemon.is_taken(channel)));
        assert!(run.ops().iter().all(|op| matches!(op, Op::Restore(..))));
    }

    #[test]
    fn an_unconfirmed_nvidia_hand_back_stays_visible_and_retried_while_resuming() {
        let mut run = Run::new(Fake { recorded: 1 << 6, reconcile_bus_busy: true, ..warm() });
        run.board().gpu_recovery = Some(Err("card absent".into()));
        run.daemon.request(Request::Pause, run.now());
        run.daemon.request(Request::Resume, run.now());
        run.board().gpu_recovery = Some(Err("card absent".into()));
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Starting);
        assert!(status.message().contains("NVIDIA automatic control unconfirmed"), "{}", status.message());
        assert!(status.message().contains("the bus is busy"), "{}", status.message());
        run.board().gpu_recovery = Some(Ok(Some(3)));
        let status = run.tick();
        assert!(!run.daemon.gpu_pending);
        assert!(!status.message().contains("NVIDIA"), "{}", status.message());
        assert!(run.board().gpu_commands.is_empty(), "no GPU command before recovery");
    }

    #[test]
    fn unreadable_records_and_an_unreadable_selection_never_claim_bios_control() {
        let identity = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let t0 = Instant::now();
        let fake = Fake { records_unreadable: true, ..warm() };
        let mut daemon = Daemon::new(fake, &identity, Config::example(), 0, Some("Waiting for the selected configuration.".into()), t0, quiet);
        let status = *daemon.tick(t0, 0, None);
        assert_eq!(status.state(), EngineState::Failed);
        assert!(status.message().starts_with("Recovery needed:"), "{}", status.message());
        assert!(!status.message().contains("Fans remain on BIOS control"));
        assert!((0..TEST_BOARD.headers.len()).all(|channel| status.channels[channel].manual == 2));
        daemon.apply_config(Ok((Config::example(), 1, Name::default())));
        daemon.tick(t0 + Duration::from_secs(1), 0, None);
        assert!(daemon.board.ops.is_empty());
    }

    #[test]
    fn a_failed_retake_after_a_firmware_takeover_keeps_the_save_and_its_hand_back() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        // The firmware takes CPU_FAN back; the retake then fails before a fresh save.
        run.board().manual &= !1;
        run.board().write_busy = true;
        run.board().fail_restores = true;
        run.tick();
        assert!(run.daemon.is_taken(0), "the earlier save is kept");
        assert_eq!(run.board().recorded & 1, 1);
        run.board().fail_restores = false;
        assert_eq!(run.daemon.release_all(run.now()), 0);
        assert!(run.ops().contains(&Op::Restore(0, 128)));
        assert_eq!(run.board().recorded, 0, "every durable record cleared by a verified hand-back");
    }

    #[test]
    fn fan_control_starting_during_the_bus_wait_prevents_the_first_manual_write() {
        let mut run = Run::new(Fake { fan_control_starts_on_lock: true, ..warm() });
        let status = run.tick();
        assert!(run.ops().is_empty(), "nothing saved or written");
        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::FanControl));
        assert_eq!(status.state(), EngineState::Paused);
    }

    #[test]
    fn fan_control_starting_during_the_bus_wait_prevents_later_writes_too() {
        for way in ["a new duty", "full duty after a failed hand-back"] {
            let (mut run, _) = steady();
            hold(&mut run, 2, Some(0));
            run.tick();
            run.ops();
            run.board().fan_control_starts_on_lock = true;
            if way == "a new duty" {
                hold(&mut run, 2, Some(70));
            } else {
                run.board().fail_restores = true;
                let now = run.now();
                run.daemon.request(Request::Pause, now);
            }
            run.ticks(8);
            let writes: Vec<Op> = run.ops().into_iter().filter(|op| matches!(op, Op::Write(..))).collect();
            assert!(writes.is_empty(), "{way}: {writes:?}");
            assert!(run.board().fan_control, "{way}: it started while a write waited");
        }
    }

    #[test]
    fn a_failed_write_and_rollback_publish_unconfirmed_ownership_until_a_fresh_read() {
        let mut run = Run::new(Fake { fail_writes: true, fail_restores: true, ..warm() });
        // Sampled automatic before the write; the write set manual, then failed, and so did rollback.
        let status = run.tick();
        assert_eq!(status.channels[0].manual, 2, "the pre-write automatic sample is not published");
        assert!(status.channels[0].applied_duty.is_nan());
        assert!(status.message().contains("rollback failed"));
        run.board().fail_writes = false;
        run.board().fail_restores = false;
        let status = run.tick();
        assert_eq!(status.channels[0].manual, 1, "a fresh read settles it");
    }

    #[test]
    fn suspend_hand_back_shares_one_deadline_cpu_and_pump_first_and_keeps_failures_through_wake() {
        let mut run = Run::new(warm());
        run.tick();
        run.ops();
        run.board().restore_bus_busy = true;
        let started = Instant::now();
        run.daemon.request(Request::Suspending, run.now());
        let elapsed = started.elapsed();
        assert!(elapsed < SUSPEND_BUDGET + Duration::from_millis(300), "{elapsed:?}");
        let waits = std::mem::take(&mut run.board().restore_waits);
        assert_eq!(waits[0].0, 0, "CPU first");
        assert_eq!(waits[1].0, 1, "then the pump");
        let total: Duration = waits.iter().map(|(_, wait)| *wait).sum();
        assert!(total <= SUSPEND_BUDGET, "{total:?}");
        assert!(CONTROLLED.iter().all(|&channel| run.daemon.is_taken(channel)));
        assert_eq!(logged("suspend hand-back: 5 unconfirmed headers"), 1);
        // Neither the save nor the durable record is dropped while asleep or at wake.
        assert_eq!(run.board().recorded, 0b1_1111);
        run.board().restore_bus_busy = false;
        run.daemon.request(Request::ResumedFromSleep, run.now());
        assert_eq!(logged("stayed manual through sleep"), 1);
        assert!(CONTROLLED.iter().all(|&channel| run.daemon.is_taken(channel)));
        assert_eq!(run.daemon.release_all(run.now()), 0);
        assert_eq!(run.board().recorded, 0);
    }

    #[test]
    fn a_failed_suspend_hand_back_is_retried_before_acknowledging() {
        let mut run = Run::new(warm());
        run.tick();
        // A transient failure: the first two attempts find the bus busy.
        run.board().failing_restores = 2;
        run.daemon.request(Request::Suspending, run.now());
        assert_eq!(logged("suspend hand-back: 0 unconfirmed headers"), 1);
        assert_eq!(run.board().manual, 0);
    }

    #[test]
    fn bios_control_is_claimed_only_for_headers_read_in_automatic_mode() {
        let identity = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let t0 = Instant::now();
        // Another tool left SYS_FAN5 manual; the selection cannot be read.
        let fake = Fake { manual: 1 << 6, ..warm() };
        let mut daemon = Daemon::new(fake, &identity, Config::example(), 0, Some("Waiting for the selected configuration.".into()), t0, quiet);
        let status = *daemon.tick(t0, 0, None);
        assert!(status.message().starts_with("Configuration unavailable. mdfan controls no fan; SYS_FAN5 read manual"), "{}", status.message());
        assert!(!status.message().contains("Fans remain on BIOS control"));
        daemon.board.busy = true;
        let status = *daemon.tick(t0 + Duration::from_secs(1), 0, None);
        assert!(status.message().contains("unconfirmed"), "{}", status.message());

        let mut run = Run::new(Fake { manual: 1 << 6, ..warm() });
        run.tick();
        let now = run.now();
        run.daemon.request(Request::Pause, now);
        let status = run.tick();
        assert!(status.message().contains("SYS_FAN5 read manual"), "{}", status.message());
        assert!(!status.message().contains("every header reads BIOS control"));
    }

    #[test]
    fn a_write_failure_is_not_hidden_behind_a_refused_configuration() {
        let mut run = Run::new(warm());
        run.tick();
        run.daemon.apply_config(Err("Default.toml: line 3".into()));
        run.board().fail_writes = true;
        run.board().manual = 0; // the firmware took everything back: rewrite, which fails
        let status = run.tick();
        assert_eq!(status.state(), EngineState::Running);
        assert!(status.message().contains("writing CPU_FAN failed"), "{}", status.message());
        assert!(status.message().contains("line 3"), "{}", status.message());
    }

    #[test]
    fn a_derived_sensor_without_valid_inputs_is_missing_in_history_not_100_degrees() {
        let mut run = Run::new(Fake { gpu: None, ..warm() });
        let section = HistoryBlock::boxed();
        let mut copy = history::History::default();
        let pid = run.daemon.tick(run.t0, 0, Some(&section)).pid;
        run.daemon.tick(run.t0 + Duration::from_secs(1), 1000, Some(&section));
        assert!(section.read(pid, &mut copy));
        let gpu_average = Config::example().sensors.iter().position(|sensor| sensor.kind.sources().contains(&fanctl_core::config::SOURCE_GPU_CORE)).unwrap();
        let slot = history::RAW_SENSORS + gpu_average;
        assert!(copy.value(slot, 0, false).is_nan(), "{}", copy.value(slot, 0, false));
        // The live status keeps its display fallback.
        assert_eq!(run.daemon.block.sensors[gpu_average].value, 100.0);
    }

    #[test]
    fn recorded_headers_are_not_touched_while_fan_control_runs() {
        let mut run = Run::new(Fake { recorded: 1 << 6, manual: 1 << 6, fan_control: true, ..warm() });
        for _ in 0..12 {
            let status = run.tick();
            assert_ne!(status.state(), EngineState::Failed, "{}", status.message());
            assert!(!status.message().starts_with("Recovery needed"), "{}", status.message());
        }
        assert!(run.ops().is_empty(), "no hand-back write while Fan Control runs");
        assert_eq!(run.board().recorded, 1 << 6);
        assert_eq!(logged("not checked yet (Fan Control is running)"), 1);
        // Fan Control exits: the next retry hands the header back, then control starts.
        run.board().fan_control = false;
        run.ticks(6);
        let ops = run.ops();
        assert_eq!(ops.first(), Some(&Op::Release(6)), "{ops:?}");
        assert_eq!(run.daemon.mode(), Mode::Controlling);
    }

    /// Fan Control, or a scan that fails, held control back from the start; SYS_FAN5 is recorded.
    fn held_back(scan_failed: bool) -> Run {
        let mut run = Run::new(Fake { recorded: 1 << 6, manual: 1 << 6, fan_control: !scan_failed, scan_fails_after: scan_failed.then_some(0), ..warm() });
        run.ticks(2);
        assert_eq!(run.daemon.mode(), Mode::Paused(if scan_failed { Pause::ScanFailed } else { Pause::FanControl }));
        run
    }

    fn fan_control_gone(run: &mut Run) {
        run.board().fan_control = false;
        run.board().scan_fails_after = None;
    }

    #[test]
    fn the_status_drops_fan_control_and_a_failed_scan_as_soon_as_they_are_over() {
        for scan_failed in [false, true] {
            let mut run = held_back(scan_failed);
            fan_control_gone(&mut run);
            run.board().reconcile_bus_busy = true;
            for n in 1..=9 {
                let status = run.tick();
                assert_eq!(status.state(), EngineState::Starting, "tick {n}: {}", status.message());
                assert!(status.message().contains("the bus is busy"), "tick {n}: {}", status.message());
                assert_eq!(run.daemon.tray_text(), "mdfan · starting");
            }
            assert!(run.ops().is_empty(), "no write before the records are checked");
            run.board().reconcile_bus_busy = false;
            run.ticks(5);
            assert_eq!(run.ops().first(), Some(&Op::Release(6)));
            assert_eq!(run.daemon.mode(), Mode::Controlling);
        }
    }

    #[test]
    fn recorded_headers_are_checked_as_soon_as_fan_control_is_gone() {
        for scan_failed in [false, true] {
            let mut run = held_back(scan_failed);
            fan_control_gone(&mut run);
            let status = run.tick();
            assert_eq!(status.state(), EngineState::Running, "{}", status.message());
            assert_eq!(run.ops().first(), Some(&Op::Release(6)), "hand-back before control");
        }
    }

    #[test]
    fn fan_control_that_comes_back_while_recovery_is_pending_is_yielded_to() {
        let mut run = held_back(false);
        run.board().reconcile_bus_busy = true;
        for _ in 0..3 {
            run.board().fan_control = false;
            assert_eq!(run.tick().state(), EngineState::Starting);
            run.board().fan_control = true;
            assert!(run.tick().message().starts_with("Fan Control is running"));
            assert_eq!(run.daemon.mode(), Mode::Paused(Pause::FanControl));
        }
        assert!(run.ops().is_empty());
    }

    #[test]
    fn a_user_pause_outlasts_fan_control_and_pending_recovery() {
        for scan_failed in [false, true] {
            // Paused while Fan Control or the scan held control back, and after that was over.
            for gone_first in [false, true] {
                let mut run = held_back(scan_failed);
                run.board().reconcile_bus_busy = true;
                if gone_first {
                    fan_control_gone(&mut run);
                    run.tick();
                    assert_eq!(run.daemon.mode(), Mode::Starting);
                }
                run.daemon.request(Request::Pause, run.now());
                fan_control_gone(&mut run);
                for busy in [true, false] {
                    run.board().reconcile_bus_busy = busy;
                    for _ in 0..12 {
                        run.tick();
                        assert_eq!(run.daemon.mode(), Mode::Paused(Pause::User));
                    }
                }
                assert_eq!(run.ops(), vec![Op::Release(6)], "only the recorded header's hand-back");
            }
        }
    }

    #[test]
    fn an_unknown_process_scan_also_defers_the_hand_back() {
        let mut run = Run::new(Fake { recorded: 1 << 6, scan_fails_after: Some(0), ..warm() });
        run.ticks(6);
        assert!(run.ops().is_empty());
        assert_eq!(run.board().recorded, 1 << 6);
        let block = *run.daemon.shutdown("test");
        assert!(block.message().contains("not checked (the process scan was incomplete)"), "{}", block.message());
    }

    #[test]
    fn a_busy_bus_at_the_first_reconcile_is_waiting_not_recovery() {
        let mut run = Run::new(Fake { recorded: 1 << 6, reconcile_bus_busy: true, ..warm() });
        for _ in 0..3 {
            let status = run.tick();
            assert_eq!(status.state(), EngineState::Starting, "{}", status.message());
            assert!(status.message().contains("the bus is busy"), "{}", status.message());
            let fresh = StatusBlock { pid: 7, tick: 1, unix_ms: 10, ..status };
            assert_eq!(crate::task::startup_result(&fresh, None, 0), None, "install keeps waiting");
        }
        assert!(!run.daemon.tray_text().contains("recovery needed"));
        assert!(run.ops().is_empty());
        run.board().reconcile_bus_busy = false;
        run.ticks(6);
        assert!(run.ops().contains(&Op::Release(6)));
        assert_eq!(run.tick().state(), EngineState::Running);
    }

    #[test]
    fn a_board_that_opens_after_failed_attempts_hands_back_recorded_headers_first() {
        use crate::opening::{HardwareWait, OpenError, WAITING};
        let identity = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let t0 = Instant::now();
        // The PawnIO service is not up for the first three attempts; SYS_FAN5 was left manual.
        let mut failures = 3;
        let mut open = || {
            if failures > 0 {
                failures -= 1;
                return Err(OpenError::retry("PawnIO could not be loaded: PawnIO call pawnio_open failed: HRESULT 0x80070002"));
            }
            Ok(Fake { recorded: 1 << 6, manual: 1 << 6, ..warm() })
        };
        let first = open().err().unwrap();
        let mut wait = HardwareWait::new(identity.clone(), first, Some(1 << 6), t0, quiet);
        let mut opened = None;
        for second in 1..=30u64 {
            let block = wait.block(second * 1000);
            assert_eq!(block.state(), EngineState::Failed);
            let message = block.message();
            assert!(message.starts_with(WAITING), "{message}");
            assert!(message.contains("pawnio_open"), "{message}");
            assert!(message.contains("SYS_FAN5") && message.contains("fanctl-poc release all"), "{message}");
            let fresh = StatusBlock { pid: 7, tick: 1, unix_ms: 10, ..block };
            assert_eq!(crate::task::startup_result(&fresh, None, 0), None, "install keeps waiting");
            assert_eq!(wait.tray_text(), "mdfan · waiting for the hardware");
            let now = t0 + Duration::from_secs(second);
            if let Some(board) = wait.attempt(now, &mut open, || Some(1 << 6)) {
                opened = Some((second, board));
                break;
            }
        }
        let (second, board) = opened.expect("opened");
        assert_eq!(second, 6, "attempts at 0, 2, 4 failed; 6 succeeded");
        assert!(wait.block(0).message().contains("attempt 3"));
        // As after any start: the recorded header first, then control.
        let mut run = Run { daemon: Daemon::new(board, &identity, Config::example(), 0, None, t0, quiet), t0, secs: second };
        run.tick();
        let ops = run.ops();
        assert_eq!(ops.first(), Some(&Op::Release(6)), "{ops:?}");
        assert_eq!(run.board().recorded & (1 << 6), 0);
        run.ticks(2);
        assert_eq!(run.tick().state(), EngineState::Running);
        assert_eq!(run.daemon.mode(), Mode::Controlling);
    }

    #[test]
    fn a_stop_while_waiting_for_the_hardware_ends_the_attempts() {
        use crate::opening::{HardwareWait, OpenError};
        let identity = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let t0 = Instant::now();
        let mut wait = HardwareWait::new(identity, OpenError::retry("the ISA bus is busy: timed out waiting for the ISA bus mutex"), Some(1 << 6), t0, quiet);
        assert!(wait.due(t0 + Duration::from_secs(2)));
        let block = wait.stop("maintenance requested a stop", 5);
        assert_eq!(block.state(), EngineState::Stopped);
        assert!(block.message().starts_with("maintenance requested a stop; mdfan was not controlling any fan"), "{}", block.message());
        assert!(block.message().contains("SYS_FAN5") && block.message().contains("fanctl-poc release all"), "{}", block.message());
        assert!(!wait.retrying());
        let later = t0 + Duration::from_secs(3600);
        assert!(!wait.due(later));
        assert!(wait.attempt(later, || -> Result<Fake, OpenError> { panic!("no attempt after a stop") }, || None).is_none());
        // An unreadable record is said so, not taken for a clear one.
        let identity = BoardIdentity::from_strings(TEST_BOARD.manufacturer, TEST_BOARD.product);
        let mut wait = HardwareWait::new(identity, OpenError::retry("busy"), None, t0, quiet);
        assert!(wait.block(1).message().contains("hand-back record could not be read"));
        assert!(wait.stop("exit from the tray", 2).message().contains("could not be read"));
    }
}
