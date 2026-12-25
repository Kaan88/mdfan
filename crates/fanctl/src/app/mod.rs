//! The window: pages over the engine config and window preferences, live values from the status source, and the
//! Apply/Revert footer, drawn the way `mockups/` shows it.
//!
//! **Who owns what.** The models are plain state: the edit state over the config, the widgets
//! (the toolkit's number fields, drop-downs, text fields and chips) and one model of the
//! Overview built by `logic`. [`FanApp::draw_all`] paints a whole frame from them (the host cuts
//! it to the damage); events change the models and ask for the redraw of what changed. The
//! one-second tick polls the status, rebuilds the Overview's model, compares it with the old one
//! and asks only for what differs, so an idle window repaints a few small rectangles a second
//! and runs no animation.
//!
//! Each page's drawing is its own module (`overview`, `curves`, `sensors`, `fans`); `layout`
//! says where everything is; `ui` holds the pieces they share.
//!
//! Deliberately not here: the engine (it is another process: `engine` names its window and its
//! task), the rules of what is shown (`logic`), and a tray icon (the engine's own).

mod color_edit;
mod configurations;
pub use configurations::{FansAction, TuneAction};
mod curves;
mod curve_types;
mod fans;
mod fan_order;
mod history;
mod icon;
mod import;
mod layout;
mod measure;
mod overview;
mod question;
mod sensors;
mod tray_settings;
mod setup;
mod start_stop;
mod settings;
mod ui;

pub use layout::Layout;

use std::time::{Duration, Instant};

use fanctl_core::board::{BoardDescription, BoardIdentity, Header, by_name, unsupported_board};
use fanctl_core::config::{
    CHANNEL_COUNT, Config, CustomSensor, FunctionKind, MixFunction, SensorKind, SOURCE_CPU_PACKAGE,
    SOURCE_GPU_CORE,
};
use fanctl_core::status::StatusBlock;
use mdshared_app::backdrop::Backdrop;
use mdshared_ui::controls::button::{self, Kind, Look as ButtonLook};
use mdshared_ui::controls::ChoiceLook;
use mdshared_ui::controls::chip::Chip;
use mdshared_ui::controls::field::{self, FramedField};
use mdshared_ui::controls::number::{self, NumberField};
use mdshared_ui::dropdown::{self, Dropdown, InputOutcome, Look as DropdownLook};
use mdshared_ui::focus::Focus;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{App, Button as MouseButton, Config as HostConfig, Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::picture::Picture;
use mdshared_ui::press::{self, Armed};
use mdshared_ui::rail::{self, Rail};
use mdshared_ui::textfield::{FieldInput, FieldOutcome};
use mdshared_ui::{chrome, glyph, platform, window};

use crate::engine::{self, Command};
use crate::logic::{self, BannerAction, EngineView, Histories, Overview, Page, Pending, Watch};
use crate::shm::StatusSource;
use crate::{update, window_settings};

/// The page icons, in the rail's order.
const PAGE_ICONS: [&str; 5] = [ui::GAUGE, ui::CURVE, glyph::CHIP, glyph::MIXER, glyph::GEAR];

/// How long the window shows a command as sent before it gives up waiting for the engine.
const WAIT: Duration = Duration::from_secs(3);
/// How often the hand-back record is read again while the engine is off.
const HAND_BACK_EVERY: Duration = Duration::from_secs(3);

/// Results from background work.
#[derive(Debug)]
pub enum Message {
    Started(Result<(), String>),
    SignIn(Option<fanctl_core::signin::SignIn>, bool),
    Update(update::Event),
    PawnIo(crate::pawnio::Event),
    ImportReady(Result<fanctl_core::fancontrol_import::Import, String>),
}

/// A caption button of the title row (the toolkit's `WinButton` is not `Hash`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cap {
    Close,
    Max,
    Min,
}

impl From<Cap> for chrome::WinButton {
    fn from(cap: Cap) -> Self {
        match cap {
            Cap::Close => chrome::WinButton::Close,
            Cap::Max => chrome::WinButton::Max,
            Cap::Min => chrome::WinButton::Min,
        }
    }
}

/// Everything the pointer can be over, the keyboard can be on, or a press can arm. The number
/// fields, drop-downs and text fields route their own events; the rest are plain targets.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum T {
    Caption(Cap),
    /// The navigation rail (its rows are the rail model's own).
    Rail,
    // Overview
    Pause,
    BannerAction,
    /// A driven fan's row: it opens the fan's profile on Curves.
    FanRow(usize),
    // Curves
    Profile(usize),
    ProfilePicker,
    CurveName,
    AddCurve,
    CurveFirst,
    CurveSecond,
    CurveOperation,
    CurveExtra,
    CurveValue(usize),
    DuplicateCurve,
    DeleteCurve,
    Graph,
    PointTemp,
    PointDuty,
    RemovePoint,
    InputDd,
    ResponseKind,
    DevUp,
    DelayUp,
    StepUp,
    DevDown,
    DelayDown,
    StepDown,
    SkipUp,
    SkipDown,
    /// "Skip the temperature band at the curve's ends" (a Standard response only).
    LimitCheck,
    NvidiaFans,
    // Sensors
    HistorySeries,
    HistoryMetric,
    HistoryRange,
    HistoryLegend,
    SensorRow(usize),
    TraySettings,
    AddSensor,
    RemoveSensor,
    SensorName,
    SensorKind,
    SensorSource,
    MixFn,
    SensorWindow,
    AddSource,
    /// The remove button of a mix sensor's source chip.
    ChipSource(usize),
    // Fans
    ChanName(u8),
    ChanProfile(u8),
    ChanMin(u8),
    StartStop,
    StartDuty(u8),
    StartDuration(u8),
    StopDuty(u8),
    /// Opens the Measure view of Start / Stop.
    Measure,
    /// Measure every fan that can be measured; Stop while one runs.
    MeasureAll,
    MeasureFan(u8),
    /// Fills Start and Stop from the stored measurements.
    UseMeasured,
    NoTach(u8),
    Identify(u8),
    FindFans,
    OrganizeFans,
    MoveFan(u8),
    FanGroup(u8),
    GroupColor(u8),
    SetupPrimary,
    SetupNo,
    SetupCancel,
    SetupName,
    SetupProfile,
    SetupTach,
    SetupCaseFan,
    ConfigList,
    Tune(TuneAction),
    TuneFans(FansAction),
    ConfigName,
    ConfigNew,
    ConfigRename,
    ConfigDelete,
    ConfigSwitch,
    ConfigConfirm,
    ConfigDiscard,
    ConfigCancel,
    // Settings
    Backdrop(Backdrop),
    StartEngineOnOpen,
    SignIn(usize),
    SignInSeconds,
    SetSignIn,
    AutoUpdates,
    CheckUpdates,
    InstallUpdate,
    InstallPawnIo,
    Import,
    Repository,
    LogsFolder,
    ConfigFolder,
    // The footer
    Apply,
    Revert,
    ImportScope,
    ImportCancel,
    ImportUse,
    // The question before a running suite ends
    LeaveScope,
    LeaveKeep,
    LeaveStop,
}

/// The response's eight number fields, in the order the layout places them.
const RESPONSE: [T; 8] =
    [T::DevUp, T::DelayUp, T::StepUp, T::DevDown, T::DelayDown, T::StepDown, T::SkipUp, T::SkipDown];
/// Every number field: the point editor's two, the response's eight, the sensor's window, and
/// each header's minimum and start/stop settings, curve values and sign-in delay.
const START_BASE: usize = 19 + CHANNEL_COUNT;
const NUMBER_COUNT: usize = START_BASE + 3 * CHANNEL_COUNT;
const NUMBERS: [T; NUMBER_COUNT] = {
    let fixed = [
        T::PointTemp,
        T::PointDuty,
        T::DevUp,
        T::DelayUp,
        T::StepUp,
        T::DevDown,
        T::DelayDown,
        T::StepDown,
        T::SkipUp,
        T::SkipDown,
        T::SensorWindow,
    ];
    let mut targets = [T::ChanMin(0); NUMBER_COUNT];
    let mut i = 0;
    while i < fixed.len() {
        targets[i] = fixed[i];
        i += 1;
    }
    while i < 11 + CHANNEL_COUNT {
        targets[i] = T::ChanMin((i - fixed.len()) as u8);
        i += 1;
    }
    while i + 1 < START_BASE {
        targets[i] = T::CurveValue(i - 11 - CHANNEL_COUNT);
        i += 1;
    }
    targets[i] = T::SignInSeconds;
    i = 0;
    while i < CHANNEL_COUNT {
        targets[START_BASE + 3 * i] = T::StartDuty(i as u8);
        targets[START_BASE + 3 * i + 1] = T::StartDuration(i as u8);
        targets[START_BASE + 3 * i + 2] = T::StopDuty(i as u8);
        i += 1;
    }
    targets
};
/// Every drop-down, including the profile picker and each header's profile.
const PROFILE_PICKER_SLOT: usize = 6 + CHANNEL_COUNT;
const HISTORY_METRIC_SLOT: usize = PROFILE_PICKER_SLOT + 1;
const HISTORY_RANGE_SLOT: usize = HISTORY_METRIC_SLOT + 1;
const SETUP_PROFILE_SLOT: usize = HISTORY_RANGE_SLOT + 1;
const CONFIG_LIST_SLOT: usize = SETUP_PROFILE_SLOT + 1;
const GROUP_SLOT: usize = CONFIG_LIST_SLOT + 7;
const DROPDOWNS: [T; GROUP_SLOT + CHANNEL_COUNT] = {
    let fixed = [
        T::InputDd,
        T::ResponseKind,
        T::SensorKind,
        T::SensorSource,
        T::MixFn,
        T::AddSource,
    ];
    let mut targets = [T::ChanProfile(0); GROUP_SLOT + CHANNEL_COUNT];
    let mut i = 0;
    while i < fixed.len() {
        targets[i] = fixed[i];
        i += 1;
    }
    while i < PROFILE_PICKER_SLOT {
        targets[i] = T::ChanProfile((i - fixed.len()) as u8);
        i += 1;
    }
    targets[PROFILE_PICKER_SLOT] = T::ProfilePicker;
    targets[HISTORY_METRIC_SLOT] = T::HistoryMetric;
    targets[HISTORY_RANGE_SLOT] = T::HistoryRange;
    targets[SETUP_PROFILE_SLOT] = T::SetupProfile;
    targets[CONFIG_LIST_SLOT] = T::ConfigList;
    targets[CONFIG_LIST_SLOT + 1] = T::AddCurve;
    targets[CONFIG_LIST_SLOT + 2] = T::AddSensor;
    targets[CONFIG_LIST_SLOT + 3] = T::CurveFirst;
    targets[CONFIG_LIST_SLOT + 4] = T::CurveSecond;
    targets[CONFIG_LIST_SLOT + 5] = T::CurveOperation;
    targets[CONFIG_LIST_SLOT + 6] = T::CurveExtra;
    i = 0;
    while i < CHANNEL_COUNT {
        targets[GROUP_SLOT + i] = T::FanGroup(i as u8);
        i += 1;
    }
    targets
};
/// Text fields in slot order.
const TEXTS: [T; 4 + CHANNEL_COUNT] = {
    let fixed = [
        T::SensorName,
    ];
    let mut targets = [T::ChanName(0); 4 + CHANNEL_COUNT];
    let mut i = 0;
    while i < fixed.len() {
        targets[i] = fixed[i];
        i += 1;
    }
    while i < targets.len() - 3 {
        targets[i] = T::ChanName((i - fixed.len()) as u8);
        i += 1;
    }
    targets[i] = T::SetupName;
    targets[i + 1] = T::ConfigName;
    targets[i + 2] = T::CurveName;
    targets
};
/// One timer per field input (the toolkit shares one name by default).
const NUM_TIMERS: [&str; NUMBER_COUNT] = [
    "curve-point-temp",
    "curve-point-duty",
    "resp-dev-up",
    "resp-delay-up",
    "resp-step-up",
    "resp-dev-down",
    "resp-delay-down",
    "resp-step-down",
    "resp-skip-up",
    "resp-skip-down",
    "sensor-window",
    "chan-min-0",
    "chan-min-1",
    "chan-min-2",
    "chan-min-3",
    "chan-min-4",
    "chan-min-5",
    "chan-min-6",
    "chan-min-7",
    "chan-min-8",
    "chan-min-9",
    "chan-min-10",
    "chan-min-11",
    "chan-min-12",
    "chan-min-13",
    "chan-min-14",
    "chan-min-15",
    "curve-low", "curve-low-duty", "curve-high", "curve-high-duty", "curve-response", "curve-step", "curve-deadband",
    "sign-in-seconds",
    "start-duty-0", "start-duration-0", "stop-duty-0",
    "start-duty-1", "start-duration-1", "stop-duty-1",
    "start-duty-2", "start-duration-2", "stop-duty-2",
    "start-duty-3", "start-duration-3", "stop-duty-3",
    "start-duty-4", "start-duration-4", "stop-duty-4",
    "start-duty-5", "start-duration-5", "stop-duty-5",
    "start-duty-6", "start-duration-6", "stop-duty-6",
    "start-duty-7", "start-duration-7", "stop-duty-7",
    "start-duty-8", "start-duration-8", "stop-duty-8",
    "start-duty-9", "start-duration-9", "stop-duty-9",
    "start-duty-10", "start-duration-10", "stop-duty-10",
    "start-duty-11", "start-duration-11", "stop-duty-11",
    "start-duty-12", "start-duration-12", "stop-duty-12",
    "start-duty-13", "start-duration-13", "stop-duty-13",
    "start-duty-14", "start-duration-14", "stop-duty-14",
    "start-duty-15", "start-duration-15", "stop-duty-15",
];
const TXT_TIMERS: [&str; 4 + CHANNEL_COUNT] = [
    "sensor-name",
    "chan-name-0",
    "chan-name-1",
    "chan-name-2",
    "chan-name-3",
    "chan-name-4",
    "chan-name-5",
    "chan-name-6",
    "chan-name-7",
    "chan-name-8",
    "chan-name-9",
    "chan-name-10",
    "chan-name-11",
    "chan-name-12",
    "chan-name-13",
    "chan-name-14",
    "chan-name-15",
    "setup-name",
    "configuration-name",
    "curve-name",
];

impl T {
    /// The page a target is drawn on; `None` for the window's own (the caption buttons, the
    /// rail, the footer).
    fn page(self) -> Option<Page> {
        Some(match self {
            T::Pause | T::BannerAction | T::FanRow(_) => Page::Overview,
            T::Profile(_)
            | T::ProfilePicker
            | T::CurveName
            | T::AddCurve
            | T::CurveFirst
            | T::CurveSecond
            | T::CurveOperation
            | T::CurveExtra
            | T::CurveValue(_)
            | T::DuplicateCurve
            | T::DeleteCurve
            | T::Graph
            | T::PointTemp
            | T::PointDuty
            | T::RemovePoint
            | T::InputDd
            | T::ResponseKind
            | T::DevUp
            | T::DelayUp
            | T::StepUp
            | T::DevDown
            | T::DelayDown
            | T::StepDown
            | T::SkipUp
            | T::SkipDown
            | T::NvidiaFans | T::LimitCheck => Page::Curves,
            T::HistorySeries
            | T::HistoryMetric
            | T::HistoryRange
            | T::HistoryLegend
            | T::SensorRow(_)
            | T::TraySettings | T::AddSensor
            | T::RemoveSensor
            | T::SensorName
            | T::SensorKind
            | T::SensorSource
            | T::MixFn
            | T::SensorWindow
            | T::AddSource
            | T::ChipSource(_) => Page::Sensors,
            T::OrganizeFans | T::StartStop | T::GroupColor(_) | T::MoveFan(..) | T::FanGroup(_) | T::ChanName(_) | T::ChanProfile(_) | T::ChanMin(_) | T::StartDuty(_) | T::StartDuration(_) | T::StopDuty(_) | T::NoTach(_) | T::Identify(_)
            | T::Measure | T::MeasureAll | T::MeasureFan(_) | T::UseMeasured => Page::Fans,
            T::SetupPrimary | T::SetupNo | T::SetupCancel | T::SetupName | T::SetupProfile | T::SetupTach | T::SetupCaseFan => Page::Fans,
            T::Backdrop(_) | T::SignIn(_) | T::SignInSeconds | T::SetSignIn | T::StartEngineOnOpen | T::AutoUpdates | T::CheckUpdates | T::InstallUpdate
            | T::InstallPawnIo | T::Import | T::Repository | T::LogsFolder | T::ConfigFolder => Page::Settings,
            T::Caption(_) | T::Rail | T::Apply | T::Revert | T::FindFans
            | T::Tune(_) | T::TuneFans(_) | T::ConfigList | T::ConfigName | T::ConfigNew | T::ConfigRename | T::ConfigDelete
            | T::ConfigSwitch | T::ConfigConfirm | T::ConfigDiscard | T::ConfigCancel
            | T::ImportScope | T::ImportCancel | T::ImportUse
            | T::LeaveScope | T::LeaveKeep | T::LeaveStop => return None,
        })
    }

    fn num_slot(self) -> Option<usize> {
        Some(match self {
            T::PointTemp => 0,
            T::PointDuty => 1,
            T::DevUp => 2,
            T::DelayUp => 3,
            T::StepUp => 4,
            T::DevDown => 5,
            T::DelayDown => 6,
            T::StepDown => 7,
            T::SkipUp => 8,
            T::SkipDown => 9,
            T::SignInSeconds => 18 + CHANNEL_COUNT,
            T::SensorWindow => 10,
            T::CurveValue(i) => 11 + CHANNEL_COUNT + i,
            T::StartDuty(i) => START_BASE + 3 * usize::from(i),
            T::StartDuration(i) => START_BASE + 3 * usize::from(i) + 1,
            T::StopDuty(i) => START_BASE + 3 * usize::from(i) + 2,
            T::ChanMin(i) => 11 + usize::from(i),
            _ => return None,
        })
    }

    fn dd_slot(self) -> Option<usize> {
        Some(match self {
            T::InputDd => 0,
            T::ResponseKind => 1,
            T::SensorKind => 2,
            T::SensorSource => 3,
            T::MixFn => 4,
            T::AddSource => 5,
            T::FanGroup(i) => GROUP_SLOT + usize::from(i),
            T::ChanProfile(i) => 6 + usize::from(i),
            T::SetupProfile => SETUP_PROFILE_SLOT,
            T::ConfigList => CONFIG_LIST_SLOT,
            T::AddCurve => CONFIG_LIST_SLOT + 1,
            T::AddSensor => CONFIG_LIST_SLOT + 2,
            T::CurveFirst => CONFIG_LIST_SLOT + 3,
            T::CurveSecond => CONFIG_LIST_SLOT + 4,
            T::CurveOperation => CONFIG_LIST_SLOT + 5,
            T::CurveExtra => CONFIG_LIST_SLOT + 6,
            T::ProfilePicker => PROFILE_PICKER_SLOT,
            T::HistoryMetric => HISTORY_METRIC_SLOT,
            T::HistoryRange => HISTORY_RANGE_SLOT,
            _ => return None,
        })
    }

    fn text_slot(self) -> Option<usize> {
        Some(match self {
            T::SensorName => 0,
            T::ChanName(i) => 1 + usize::from(i),
            T::SetupName => 1 + CHANNEL_COUNT,
            T::ConfigName => 2 + CHANNEL_COUNT,
            T::CurveName => 3 + CHANNEL_COUNT,
            _ => return None,
        })
    }

    /// A number field: it commits its typed text when the keyboard leaves it.
    fn is_number(self) -> bool {
        self.num_slot().is_some()
    }

    fn is_text(self) -> bool {
        self.text_slot().is_some()
    }

    /// A target armed by a press on it and taken by the release, or by Enter or Space.
    fn is_button(self) -> bool {
        (self.page() == Some(Page::Settings) && !self.is_number()) || matches!(
            self,
            T::Caption(_)
                | T::Pause
                | T::BannerAction
                | T::FanRow(_)
                | T::Profile(_)
                | T::DuplicateCurve
                | T::DeleteCurve
                | T::RemovePoint
                | T::NvidiaFans | T::LimitCheck
                | T::SensorRow(_)
                | T::TraySettings
                | T::RemoveSensor
                | T::NoTach(_)
                | T::Identify(_)
                | T::OrganizeFans | T::StartStop | T::GroupColor(_) | T::MoveFan(..)
                | T::Measure | T::MeasureAll | T::MeasureFan(_) | T::UseMeasured
                | T::FindFans
                | T::SetupPrimary
                | T::SetupNo
                | T::SetupCancel
                | T::SetupTach | T::SetupCaseFan
                | T::Tune(_) | T::TuneFans(_) | T::ConfigNew | T::ConfigRename | T::ConfigDelete | T::ConfigSwitch
                | T::ConfigConfirm | T::ConfigDiscard | T::ConfigCancel
                | T::Apply
                | T::Revert
        )
    }
}

/// A number field and the input that edits its text.
struct NumField {
    nf: NumberField,
    input: FieldInput,
}

/// A framed text field and the input that edits it.
struct TxtField {
    field: FramedField,
    input: FieldInput,
}

/// Everything the window keeps: the edit state over the config, the widgets, the status.
pub struct FanApp {
    pub pal: mdshared_ui::theme::Palette,
    pub page: Page,
    // The edit state.
    saved: Config,
    pub edit: Config,
    /// The config file did not exist: Apply would create it.
    pub fresh: bool,
    /// The config file is there but did not parse: shown until a save succeeds.
    pub load_error: Option<String>,
    /// Why the last Apply was refused.
    errors: Vec<String>,
    deletion_block: Option<String>,
    pub pending: Pending,
    wizard: Option<crate::wizard::Wizard>,
    configurations: Option<configurations::Manager>,
    import_dialog: Option<import::ImportDialog>,
    question: Option<question::Question>,
    // Selections.
    pub cur_profile: usize,
    /// The Standard responses switched to Direct this session, by profile, so going back to
    /// Smoothed restores them instead of the defaults.
    response_memory: logic::ResponseMemory,
    pub cur_sensor: Option<usize>,
    sel_point: Option<usize>,
    list_scroll: f32,
    sensor_scroll: f32,
    /// The wheel remainder kept for the focused field's next turn (touchpads send fractions).
    wheel_rem: f32,
    // The status, and what the window keeps from it.
    source: Box<dyn StatusSource>,
    board: BoardIdentity,
    pub status: Option<StatusBlock>,
    fan_scroll: usize,
    organizing: bool,
    start_stop: bool,
    measure: measure::Measure,
    fan_drag: Option<u8>,
    fan_motion: Option<(u8, Instant, f32, f32)>,
    group_color: Option<color_edit::ColorEdit<u8>>,
    overview_scroll: usize,
    view: EngineView,
    watch: [Watch; 2],
    hist: Histories,
    history: history::Chart,
    tray_picker: tray_settings::Picker,
    pub overview: Overview,
    // Commands to the engine that were sent and not answered yet.
    starting: bool,
    start_error: Option<String>,
    /// This launch may start a stopped engine when it opens (a real window, not the demo or a
    /// smoke run), and whether it has decided that once already.
    auto_start: bool,
    /// The tray opened this window for an update.
    show_update: bool,
    auto_start_decided: bool,
    /// The hand-back record, read while the engine is off, and when.
    hand_back: Option<(Result<u32, String>, Instant)>,
    pause_sent: Option<Instant>,
    resume_sent: Option<Instant>,
    identify_sent: [Option<Instant>; CHANNEL_COUNT],
    /// Why the last command to the engine could not be sent.
    engine_error: Option<String>,
    /// The wall clock of the last poll: a long gap fills the histories with gaps.
    last_poll: Option<u64>,
    // The graph.
    drag: Option<usize>,
    hover_point: Option<usize>,
    /// The number field whose text part holds a press (its release ends the selection drag).
    text_press: Option<T>,
    // The window's chrome.
    rail: Rail,
    logo: Option<Picture>,
    maximized: bool,
    // The widgets.
    nums: Vec<NumField>,
    texts: Vec<TxtField>,
    dds: Vec<Dropdown<usize>>,
    chips: Vec<Chip>,
    // Shared state.
    pressed: Armed<T>,
    focus: Focus<T>,
    pub layout: Option<Layout>,
    pointer: Option<(f32, f32)>,
    hover: Option<T>,
    /// The number field's part the pointer is over.
    hover_num: Option<(T, number::Hit)>,
    /// The last cursor the window asked for, so it is told only on a change.
    last_cursor: mdshared_ui::cursor::Cursor,
    high_contrast: bool,
    /// The system's caret-blink time; `None` when the system disables blinking.
    blink: Option<Duration>,
    /// `--seconds N`: when the window closes itself (a smoke run).
    seconds: Option<u64>,
    settings: settings::State,
    saver: mdshared_ui::window_state::Saver,
}

impl FanApp {
    pub fn new(
        mut saved: Config,
        fresh: bool,
        load_error: Option<String>,
        source: Box<dyn StatusSource>,
        seconds: Option<u64>,
    ) -> FanApp {
        let board = source.board_identity();
        saved.channels = logic::expand_channels(saved.channels, board.description);
        let mut nums: Vec<NumField> = Vec::with_capacity(NUM_TIMERS.len());
        for (slot, timer) in NUM_TIMERS.iter().enumerate() {
            let (min, max, step, decimals) = match slot {
                0 => (0.0, 150.0, 0.5, 1),   // the point's temperature
                1 => (0.0, 100.0, 1.0, 0),   // the point's duty
                2 | 5 => (0.0, 20.0, 0.5, 1), // a hysteresis band
                3 | 6 => (0.0, 60.0, 1.0, 0), // a response delay
                i if i == 18 + CHANNEL_COUNT => (1., f64::from(fanctl_core::signin::MAX_SECONDS), 1., 0),
                10 => (1.0, 300.0, 1.0, 0),  // a sensor's window
                _ => (0.0, 100.0, 1.0, 0),
            };
            nums.push(NumField {
                nf: NumberField::new(min, max, step, min).decimals(decimals),
                input: FieldInput::new().timer_name(timer),
            });
        }
        let texts: Vec<TxtField> = TXT_TIMERS
            .iter()
            .map(|timer| TxtField { field: FramedField::new(), input: FieldInput::new().timer_name(timer) })
            .collect();
        let mut dds: Vec<Dropdown<usize>> =
            (0..DROPDOWNS.len()).map(|_| Dropdown::new(Vec::<(usize, String)>::new(), 0)).collect();
        dds[1] = Dropdown::new(vec![(0, "Smoothed"), (1, "Direct")], 0);
        dds[2] = Dropdown::new(Self::sensor_kinds(board.description), 0);
        dds[4] = Dropdown::new(vec![(0, "Minimum"), (1, "Maximum"), (2, "Delta"), (3, "Average"), (4, "Sum"), (5, "Subtract")], 3);
        dds[T::HistoryMetric.dd_slot().unwrap()] = Dropdown::new([(0, "Duty %"), (1, "RPM")], 0);
        dds[T::HistoryRange.dd_slot().unwrap()] = Dropdown::new(history::RANGES, 0);
        let mut app = FanApp {
            pal: ui::palette(platform::system_is_dark(), false),
            page: Page::Overview,
            saved: saved.clone(),
            edit: saved,
            fresh,
            load_error,
            errors: Vec::new(),
            deletion_block: None,
            pending: Pending::default(),
            wizard: None,
            configurations: None,
            import_dialog: None,
            question: None,
            cur_profile: 0,
            response_memory: logic::ResponseMemory::default(),
            cur_sensor: None,
            sel_point: None,
            list_scroll: 0.0,
            sensor_scroll: 0.0,
            wheel_rem: 0.0,
            source,
            board,
            status: None,
            fan_scroll: 0,
            organizing: false,
            start_stop: false,
            measure: measure::Measure::default(),
            fan_drag: None,
            fan_motion: None,
            group_color: None,
            overview_scroll: 0,
            view: EngineView::Off,
            watch: [Watch::default(); 2],
            hist: Histories::new(),
            history: history::Chart::default(),
            tray_picker: Default::default(),
            overview: Overview::default(),
            starting: false,
            start_error: None,
            auto_start: false,
            show_update: false,
            auto_start_decided: false,
            hand_back: None,
            pause_sent: None,
            resume_sent: None,
            identify_sent: [None; CHANNEL_COUNT],
            engine_error: None,
            last_poll: None,
            drag: None,
            hover_point: None,
            text_press: None,
            rail: Rail::new(Vec::new()),
            logo: ui::load_logo(),
            maximized: false,
            nums,
            texts,
            dds,
            chips: Vec::new(),
            pressed: Armed::new(),
            focus: Focus::new(),
            layout: None,
            pointer: None,
            hover: None,
            hover_num: None,
            last_cursor: mdshared_ui::cursor::Cursor::Default,
            high_contrast: false,
            blink: platform::caret_blink_time(),
            seconds,
            settings: settings::State::default(),
            saver: mdshared_ui::window_state::Saver::new(),
        };
        app.sync_all();
        app
    }

    pub fn with_window_settings(mut self, path: Option<std::path::PathBuf>, demo: bool) -> FanApp {
        if let Some(path) = &path {
            self.settings.prefs = window_settings::Preferences::load(path);
            if let Some(place) = &self.settings.prefs.place {
                self.saver = mdshared_ui::window_state::Saver::new().with_saved(place);
            }
        }
        self.settings.path = path;
        self.settings.demo = demo;
        self
    }

    /// Lets this launch start a stopped engine when it opens, if the setting allows it.
    pub fn with_auto_start(mut self, allowed: bool) -> FanApp {
        self.auto_start = allowed;
        self
    }

    /// Opens on Settings with an update check.
    pub fn with_show_update(mut self, show: bool) -> FanApp {
        self.show_update = show;
        self
    }

    /// Whether this window starts the engine now, decided once per launch right after the
    /// first status poll. `update_busy`: an update, Setup or a PawnIO install is running
    /// elsewhere. A later stop (a tray Exit with the window open) is never undone from here.
    fn auto_start_due(&mut self, update_busy: bool) -> bool {
        let enabled = self.auto_start && !self.settings.demo && self.settings.prefs.start_engine_on_open;
        let busy = update_busy || self.settings.update_work_at_start();
        let start = logic::auto_start_engine(enabled, &self.view, busy, self.auto_start_decided);
        self.auto_start_decided = true;
        start && !self.starting
    }

    // ---- widget sync --------------------------------------------------------------------------

    /// Rebuilds every widget from the edit config (after a revert, an apply or a selection
    /// change). Not called per frame.
    fn sync_all(&mut self) {
        self.sync_curves();
        self.sync_channels();
        if self.cur_sensor.is_some_and(|i| i >= self.edit.sensors.len()) {
            self.cur_sensor = Some(self.edit.sensors.len().saturating_sub(1));
        }
        if self.cur_sensor.is_none() && !self.edit.sensors.is_empty() {
            self.cur_sensor = Some(0);
        }
        self.sync_sensor_editor();
        self.after_edit();
    }

    /// The rail's rows, with a count on each page that has unsaved changes, so they are not
    /// lost from sight on another page.
    fn sync_rail(&mut self) {
        let focused = self.rail.focused();
        let mut items: Vec<_> = Page::ALL
            .into_iter()
            .zip(PAGE_ICONS)
            .map(|(page, icon)| {
                let mut item = rail::Item::new(page.index() as u32, icon, page.label());
                if page == Page::Settings {
                    item = item.at_foot();
                }
                if let Some(count) = self.pending.count_on(page) {
                    item = item.badge(rail::Badge::accent(u64::from(count)));
                }
                item
            })
            .collect();
        if self.configurations.is_some() {
            items.insert(0, rail::Item::new(configurations::RAIL_ID, glyph::FOLDER, "Configurations"));
        }
        self.rail = Rail::new(items);
        self.rail.set_selected(if self.configurations_open() { configurations::RAIL_ID } else { self.page.index() as u32 });
        self.rail.focus(focused);
    }

    /// The profile being edited.
    fn profile(&self) -> Option<&fanctl_core::config::Profile> {
        self.edit.profiles.get(self.cur_profile)
    }

    /// The edited profile's curve.
    pub fn cur_points(&self) -> Vec<(f32, u8)> {
        self.profile().map(|p| p.speed_profile.clone()).unwrap_or_default()
    }

    /// The edited profile's response, as the two sentences show it; `None` when it follows its
    /// curve directly.
    pub fn cur_response(&self) -> Option<logic::Response> {
        self.profile().and_then(|p| logic::response(&p.function))
    }

    /// The curve editor's widgets from the edited profile. A profile opens with the point
    /// nearest its live temperature selected, else the last one.
    fn sync_curves(&mut self) {
        if self.cur_profile >= self.edit.profiles.len() {
            self.cur_profile = 0;
        }
        let name = self.profile().map(|p| p.name.clone()).unwrap_or_default();
        self.texts[T::CurveName.text_slot().unwrap()].field.field_mut().set_text(&name);
        self.sel_point = logic::nearest_point(&self.cur_points(), self.live_temp());
        self.drag = None;
        self.hover_point = None;
        let sensor = self.profile().map(|p| p.sensor.clone()).unwrap_or_default();
        // A source the config does not have gets its own "(missing: …)" entry, selected, so
        // the drop-down does not quietly claim another source.
        let missing = self.missing_source(&sensor).filter(|_| !sensor.is_empty());
        let options = self.sensor_options(missing.as_deref());
        let selected = self.sensor_option_index(&sensor).unwrap_or(options.len() - 1);
        self.dds[0] = Dropdown::new(options, selected);
        self.sync_picker();
        self.sync_curve_types();
        self.sync_response();
        self.sync_point_fields();
    }

    fn sync_picker(&mut self) {
        self.dds[PROFILE_PICKER_SLOT] = Dropdown::new(
            self.edit.profiles.iter().enumerate().map(|(i, profile)| (i, profile.name.clone())),
            self.cur_profile,
        );
    }

    /// The point editor's two number fields, from the selected point.
    fn sync_point_fields(&mut self) {
        let points = self.cur_points();
        if let Some(&(temp, duty)) = self.sel_point.and_then(|i| points.get(i)) {
            self.nums[0].nf.set_value(f64::from(temp));
            self.nums[1].nf.set_value(f64::from(duty));
        }
    }

    /// The response's eight number fields, as the engine reads them, and the kind's drop-down.
    fn sync_response(&mut self) {
        let Some(function) = self.profile().map(|p| p.function.clone()) else {
            return;
        };
        let standard = matches!(function.kind, FunctionKind::Standard { .. });
        self.dds[1].select(usize::from(!standard));
        let Some(response) = logic::response(&function) else {
            return;
        };
        for (k, (least, greatest, value, decimals)) in logic::response_fields(&response).into_iter().enumerate() {
            let field = &mut self.nums[2 + k];
            // A field whose range moved is made again (a number field's range is fixed at its
            // making); otherwise only its value is set.
            if field.nf.min() != least || field.nf.max() != greatest || field.nf.decimal_places() != decimals {
                let step = if decimals > 0 { 0.5 } else { 1.0 };
                field.nf = NumberField::new(least, greatest, step, value).decimals(decimals);
            } else {
                field.nf.set_value(value);
            }
        }
    }

    /// The fan rows' widgets: names, profile drop-downs and minimums.
    fn sync_channels(&mut self) {
        let mut options = vec![(0usize, "BIOS control".to_string())];
        for (k, profile) in self.edit.profiles.iter().enumerate() {
            options.push((k + 1, profile.name.clone()));
        }
        for i in 0..CHANNEL_COUNT {
            let (name, profile, min_duty) = match logic::channel_of(&self.edit, i) {
                Some(channel) => (channel.name.clone(), self.edit.profile_for(channel).cloned(), f64::from(channel.min_duty)),
                None => (logic::spare_name(i), None, 0.0),
            };
            let label = if self.organizing {
                self.edit.fan_group(i as u8).and_then(|g| g.name.as_deref()).unwrap_or_default()
            } else { &name };
            self.texts[1 + i].field.field_mut().set_text(label);
            let selected = profile
                .as_deref()
                .and_then(|name| self.edit.profiles.iter().position(|p| p.name == name))
                .map_or(0, |k| k + 1);
            self.dds[6 + i] = Dropdown::new(options.clone(), selected);
            self.dds[GROUP_SLOT + i] = self.group_picker(i);
            let floor = f64::from(self.headers().get(i).map_or(0, |header| header.configured(logic::channel_of(&self.edit, i)).min_duty()));
            self.sync_start_stop(i);
            self.nums[11 + i].nf = NumberField::new(floor, 100.0, 1.0, min_duty.max(floor));
        }
    }

    fn sensor_kinds(description: Option<&BoardDescription>) -> Vec<(usize, &'static str)> {
        let mut kinds = curve_types::SENSOR_TYPES.to_vec();
        if description.is_some_and(|b| b.chip == "IT8689E") {
            let base = curve_types::SENSOR_TYPES.len();
            kinds.extend([(base, "Board T1"), (base + 1, "Board T2"), (base + 2, "Board T5")]);
        }
        kinds
    }

    /// The sensor editor's widgets from `edit.sensors[cur_sensor]`.
    fn sync_sensor_editor(&mut self) {
        let kinds = Self::sensor_kinds(self.description());
        if self.dds[2].options().len() != kinds.len() {
            self.dds[2] = Dropdown::new(kinds.clone(), 0);
        }
        self.dds[T::AddSensor.dd_slot().unwrap()] = Dropdown::new(kinds, 0).with_placeholder("Add sensor");
        let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get(i)).cloned() else {
            self.texts[0].field.field_mut().set_text("");
            self.dds[2].select(0);
            self.chips.clear();
            self.dds[3] = Dropdown::new(self.sensor_options(None), 0);
            return;
        };
        self.texts[0].field.field_mut().set_text(&sensor.name);
        let mut window = 20.0f64;
        let mut mixfn = 3usize;
        let mut source_index: Option<usize> = None;
        let kind = match &sensor.kind {
            SensorKind::Offset { source, degrees, proportional } => {
                source_index = self.sensor_option_index(source);
                window = *degrees;
                if *proportional { 5 } else { 3 }
            }
            SensorKind::File { slot } => {
                window = f64::from(*slot);
                4
            }
            SensorKind::BoardTemperature { input } => {
                curve_types::SENSOR_TYPES.len()
                    + fanctl_core::config::BOARD_INPUTS.iter().position(|i| i == input).unwrap_or(0)
            }
            SensorKind::TimeAverage { source, time_window_seconds } => {
                window = f64::from(*time_window_seconds);
                source_index = self.sensor_option_index(source);
                0
            }
            SensorKind::ExponentialMovingAvg { source, time_window_seconds } => {
                window = f64::from(*time_window_seconds);
                source_index = self.sensor_option_index(source);
                1
            }
            SensorKind::Mix { mix_function, sources } => {
                mixfn = match mix_function {
                    MixFunction::Min => 0,
                    MixFunction::Max => 1,
                    MixFunction::Delta => 2,
                    MixFunction::Avg => 3,
                    MixFunction::Sum => 4,
                    MixFunction::Subtract => 5,
                };
                self.chips = sources.iter().map(|s| Chip::new(self.sensor_label(s)).removable()).collect();
                2
            }
        };
        // The input's source, shown as missing when nothing by that name exists any more.
        let missing = match &sensor.kind {
            SensorKind::TimeAverage { source, .. } | SensorKind::ExponentialMovingAvg { source, .. } => {
                self.missing_source(source)
            }
            SensorKind::Offset { source, .. } => self.missing_source(source),
            SensorKind::File { .. } | SensorKind::BoardTemperature { .. } | SensorKind::Mix { .. } => None,
        };
        let options = self.sensor_options(missing.as_deref());
        let selected = source_index.or(missing.map(|_| options.len() - 1)).unwrap_or(0);
        self.dds[2].select(kind);
        self.dds[4].select(mixfn);
        let (min, max) = match kind { 3 | 5 => (-100.0, 100.0), 4 => (1.0, 16.0), _ => (1.0, 300.0) };
        self.nums[10].nf = NumberField::new(min, max, 1.0, window).decimals(if matches!(kind, 3 | 5) { 2 } else { 0 });
        self.dds[3] = Dropdown::new(options, selected);
        self.dds[5] = Dropdown::new(self.addable_sources(), 0).with_placeholder("Add\u{2026}");
        if kind != 2 {
            self.chips.clear();
        }
    }

    /// Which option of [`FanApp::sensor_options`] names the config source `source`; `None` for
    /// a source nothing in the config has any more (a sensor removed or renamed), so the
    /// caller can show it as missing instead of quietly some other source.
    fn sensor_option_index(&self, source: &str) -> Option<usize> {
        match source {
            SOURCE_CPU_PACKAGE => Some(0),
            SOURCE_GPU_CORE => Some(1),
            name => self.edit.sensors.iter().position(|s| s.name == name).map(|i| 2 + i),
        }
    }

    /// The source a profile or sensor reads that the config does not have, if it is such one.
    fn missing_source(&self, source: &str) -> Option<String> {
        self.sensor_option_index(source).is_none().then(|| source.to_string())
    }

    /// `(index, label)` of every temperature source: the two built-ins, then the custom
    /// sensors in the config's order, then `missing` (when given) as a trailing entry that
    /// names no real source. The index maps through [`FanApp::sensor_option_value`].
    fn sensor_options(&self, missing: Option<&str>) -> Vec<(usize, String)> {
        let mut options = vec![(0usize, "CPU package".to_string()), (1, "GPU core".to_string())];
        for (i, sensor) in self.edit.sensors.iter().enumerate() {
            options.push((2 + i, sensor.name.clone()));
        }
        if let Some(name) = missing {
            options.push((options.len(), format!("(missing: {name})")));
        }
        options
    }

    /// The config's name of a source the drop-downs list at `i`; empty for the
    /// "(missing: …)" entry, which names no source.
    fn sensor_option_value(&self, i: usize) -> String {
        match i {
            0 => SOURCE_CPU_PACKAGE.to_string(),
            1 => SOURCE_GPU_CORE.to_string(),
            n => self.edit.sensors.get(n - 2).map_or_else(String::new, |s| s.name.clone()),
        }
    }

    /// The label a profile's sensor is shown under: the two hardware readings by name, a
    /// derived sensor by its own.
    fn sensor_label(&self, sensor: &str) -> String {
        match sensor {
            SOURCE_CPU_PACKAGE => "CPU package".to_string(),
            SOURCE_GPU_CORE => "GPU core".to_string(),
            name => name.to_string(),
        }
    }

    /// Sources a new mix source may take: the built-ins and every sensor before the selected
    /// one (the config's own rule, so Apply can pass validation), less the ones already used.
    /// Each option's value is its index in [`FanApp::sensor_option_value`].
    fn addable_sources(&self) -> Vec<(usize, String)> {
        let Some(cur) = self.cur_sensor else {
            return Vec::new();
        };
        let existing = self
            .cur_sensor_sensor()
            .map(|s| match &s.kind {
                SensorKind::Mix { sources, .. } => sources.clone(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        let mut out = vec![(0usize, "CPU package".to_string()), (1, "GPU core".to_string())];
        for (i, sensor) in self.edit.sensors.iter().take(cur).enumerate() {
            out.push((2 + i, sensor.name.clone()));
        }
        out.retain(|(i, _)| !existing.contains(&self.sensor_option_value(*i)));
        out
    }

    fn cur_sensor_sensor(&self) -> Option<&CustomSensor> {
        self.cur_sensor.and_then(|i| self.edit.sensors.get(i))
    }

    /// Whether the selected sensor is a mix (its editor shows the function and the chips).
    pub fn sensor_is_board(&self) -> bool {
        self.cur_sensor.and_then(|i| self.edit.sensors.get(i))
            .is_some_and(|s| matches!(s.kind, SensorKind::BoardTemperature { .. }))
    }

    pub fn sensor_is_mix(&self) -> bool {
        self.dds[2].selected() == Some(2)
    }

    // ---- edits --------------------------------------------------------------------------------

    /// A committed number value into the edit config, by its target.
    fn store_number(&mut self, t: T, v: f64) {
        match t {
            T::SignInSeconds => { self.settings.seconds = v as u16; return; }
            T::PointTemp | T::PointDuty => self.move_point(t, v),
            T::CurveValue(i) => self.store_curve_value(i, v),
            T::DevUp => self.edit_response(|f| logic::set_deviance_up(f, v as f32)),
            T::DelayUp => self.edit_response(|f| logic::set_delay_up(f, v as u8)),
            T::StepUp => self.edit_response(|f| logic::set_step_up(f, v as u8)),
            T::DevDown => self.edit_response(|f| logic::set_deviance_down(f, v as f32)),
            T::DelayDown => self.edit_response(|f| logic::set_delay_down(f, v as u8)),
            T::StepDown => self.edit_response(|f| logic::set_step_down(f, v as u8)),
            T::SkipUp => self.edit_response(|f| logic::set_skip_up(f, v as u8)),
            T::SkipDown => self.edit_response(|f| logic::set_skip_down(f, v as u8)),
            T::SensorWindow => {
                if let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get_mut(i))
                {
                    match &mut sensor.kind {
                        SensorKind::TimeAverage { time_window_seconds, .. }
                        | SensorKind::ExponentialMovingAvg { time_window_seconds, .. } => *time_window_seconds = v as u16,
                        SensorKind::Offset { degrees, .. } => *degrees = v,
                        SensorKind::File { slot } => *slot = v as u8,
                        SensorKind::BoardTemperature { .. } | SensorKind::Mix { .. } => {}
                    }
                }
            }
            T::StartDuty(i) | T::StartDuration(i) | T::StopDuty(i) => {
                if let Some(c) = self.edit.channels.iter_mut().find(|c| c.index == i) {
                    match t {
                        T::StartDuty(_) => c.start_duty = v as u8,
                        T::StartDuration(_) => c.start_duration_ms = v as u32,
                        _ => c.stop_duty = v as u8,
                    }
                }
            }
            T::ChanMin(i) => {
                let index = i;
                if let Some(channel) = self.edit.channels.iter_mut().find(|c| c.index == index) {
                    channel.min_duty = v as u8;
                }
            }
            _ => {}
        }
        self.after_edit();
    }

    /// Changes the edited profile's function and shows the result in the response's fields.
    fn edit_response(&mut self, edit: impl FnOnce(&mut fanctl_core::config::Function)) {
        if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
            edit(&mut profile.function);
        }
        self.sync_response();
    }

    /// The selected point typed to a new temperature (`PointTemp`) or duty (`PointDuty`),
    /// landed where a drag to that value would: clamped to the field's own range (0..150 °C)
    /// and kept strictly between its neighbours, with the graph's axis widening to hold it on
    /// the next frame rather than the point being pulled into the axis.
    fn move_point(&mut self, t: T, v: f64) {
        let points = self.cur_points();
        let Some(i) = self.sel_point else { return };
        let Some(&(temp, duty)) = points.get(i) else { return };
        let (lo, hi) = (logic::TEMP_FIELD_MIN, logic::TEMP_FIELD_MAX);
        let moved = if t == T::PointTemp {
            logic::drag_point_in(&points, i, v as f32, f32::from(duty), lo, hi)
        } else {
            logic::drag_point_in(&points, i, temp, v as f32, lo, hi)
        };
        if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
            profile.speed_profile[i] = moved;
        }
        self.sync_point_fields();
    }

    /// The text of a text field into the edit config.
    fn store_text(&mut self, t: T) {
        match t {
            T::CurveName if self.can_name_curve() => {
                // Only unassigned curves have a name field. Never rewrite fan assignments
                // while a partially typed name happens to match another curve.
                if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
                    profile.name = self.texts[t.text_slot().unwrap()].field.text().to_string();
                    self.sync_picker();
                    self.sync_channels();
                }
            }
            T::SensorName => {
                let name = self.texts[0].field.text().to_string();
                // The rename goes through `rename_sensor`, so the profiles that read the
                // sensor and the mixes that take it follow the new name.
                if let Some(index) = self.cur_sensor {
                    logic::rename_sensor(&mut self.edit, index, &name);
                }
            }
            T::ChanName(i) if self.organizing => {
                let name = self.texts[1 + usize::from(i)].field.text().to_string();
                if let Some(group) = self.edit.fan_layout.iter_mut().find(|g| g.name.is_some() && g.members.contains(&i)) {
                    group.name = Some(name);
                    for j in 0..CHANNEL_COUNT {
                        self.dds[GROUP_SLOT + j] = self.group_picker(j);
                    }
                }
            }
            T::ChanName(i) => {
                let name = self.texts[1 + usize::from(i)].field.text().to_string();
                let index = i;
                if let Some(channel) = self.edit.channels.iter_mut().find(|c| c.index == index) {
                    channel.name = name;
                }
            }
            T::SetupName | T::ConfigName => return,
            _ => {}
        }
        self.after_edit();
    }

    /// After anything changed in the edit config: what is pending, the rail's counts, and the
    /// Overview (its chips and marks come from the config).
    fn after_edit(&mut self) {
        self.deletion_block = None;
        self.pending = logic::pending(&self.saved, &self.edit);
        self.sync_rail();
        self.rebuild_overview();
    }

    /// A choice in one of the drop-downs.
    fn choose(&mut self, t: T, choice: usize) {
        match t {
            T::AddCurve => self.new_curve_type(choice),
            T::AddSensor => {
                self.add_sensor();
                self.choose_sensor(T::SensorKind, choice);
            }
            T::CurveFirst | T::CurveSecond | T::CurveOperation | T::CurveExtra => self.choose_curve_input(t, choice),
            T::ProfilePicker => self.select_profile(choice),
            T::HistoryMetric => {
                self.history.reset_motion();
                self.history.rpm = choice == 1;
                self.history.invalidate();
                return;
            }
            T::HistoryRange => {
                self.history.minutes = history::RANGES[choice].0;
                self.history.invalidate();
                return;
            }
            T::InputDd => {
                let value = self.sensor_option_value(choice);
                // The "(missing: …)" entry names no source: choosing it changes nothing.
                if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile)
                    && !value.is_empty()
                {
                    if value != fanctl_core::config::SOURCE_GPU_CORE
                        && self.edit.nvidia_profile.as_ref() == Some(&profile.name)
                    {
                        self.edit.nvidia_profile = None;
                    }
                    profile.sensor = value;
                }
            }
            T::ResponseKind => {
                if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
                    logic::set_response_kind(
                        &mut profile.function,
                        self.cur_profile,
                        choice == 0,
                        &mut self.response_memory,
                    );
                }
                self.sync_response();
            }
            T::ChanProfile(i) => self.assign_fan_profile(i,choice),
            T::FanGroup(i) => {
                if let Some(&value) = self.dds[GROUP_SLOT + usize::from(i)].value(choice) {
                    self.group_with(i, value);
                    if value == usize::MAX && self.edit.fan_group(i).is_some() {
                        self.focus.focus(T::ChanName(i));
                        self.texts[1 + usize::from(i)].field.field_mut().select_all();
                    }
                }
            }
            T::SensorKind | T::SensorSource | T::MixFn | T::AddSource => self.choose_sensor(t, choice),
            T::SetupProfile | T::ConfigList => return,
            _ => {}
        }
        self.after_edit();
    }

    /// A choice in the sensor editor: its kind, its input, its function, or a source to add.
    fn choose_sensor(&mut self, t: T, choice: usize) {
        let Some(index) = self.cur_sensor else {
            return;
        };
        let source_value = self.sensor_option_value(choice);
        // `choice` is the index in `add_source_dd`, whose option value is the source's index.
        let add_value = self.dds[5].value(choice).copied().map(|v| self.sensor_option_value(v));
        let Some(sensor) = self.edit.sensors.get_mut(index) else {
            return;
        };
        match t {
            T::SensorKind => {
                // The kind keeps what it can of the old one: a mix's first source, an
                // average's window.
                let (source, window) = match &sensor.kind {
                    SensorKind::File { .. } => (SOURCE_CPU_PACKAGE.to_string(), 20),
                    SensorKind::Offset { source, .. } => (source.clone(), 20),
                    SensorKind::TimeAverage { source, time_window_seconds }
                    | SensorKind::ExponentialMovingAvg { source, time_window_seconds } => {
                        (source.clone(), *time_window_seconds)
                    }
                    SensorKind::BoardTemperature { .. } => (SOURCE_CPU_PACKAGE.to_string(),20),
                    SensorKind::Mix { sources, .. } => {
                        (sources.first().cloned().unwrap_or_else(|| SOURCE_CPU_PACKAGE.to_string()), 20)
                    }
                };
                sensor.kind = match choice {
                    0 => SensorKind::TimeAverage { source, time_window_seconds: window },
                    1 => SensorKind::ExponentialMovingAvg { source, time_window_seconds: window },
                    3 | 5 => SensorKind::Offset { source, degrees: 0.0, proportional: choice == 5 },
                    4 => SensorKind::File { slot: 1 },
                    6..=8 => SensorKind::BoardTemperature {
                        input: fanctl_core::config::BOARD_INPUTS[choice - curve_types::SENSOR_TYPES.len()],
                    },
                    _ => SensorKind::Mix { mix_function: MixFunction::Avg, sources: vec![source] },
                };
            }
            T::MixFn => {
                if let SensorKind::Mix { mix_function, .. } = &mut sensor.kind {
                    *mix_function = match choice {
                        0 => MixFunction::Min,
                        1 => MixFunction::Max,
                        2 => MixFunction::Delta,
                        3 => MixFunction::Avg,
                        4 => MixFunction::Sum,
                        _ => MixFunction::Subtract,
                    };
                }
            }
            T::SensorSource => match &mut sensor.kind {
                SensorKind::File { .. } => {}
                SensorKind::Offset { source, .. } |
                SensorKind::TimeAverage { source, .. } | SensorKind::ExponentialMovingAvg { source, .. } => {
                    // The "(missing: …)" entry names no source: choosing it changes nothing.
                    if !source_value.is_empty() {
                        *source = source_value;
                    }
                }
                SensorKind::BoardTemperature { .. } | SensorKind::Mix { .. } => {}
            },
            T::AddSource => {
                if let Some(value) = add_value
                    && let SensorKind::Mix { sources, .. } = &mut sensor.kind
                    && !sources.contains(&value)
                {
                    sources.push(value);
                }
            }
            _ => {}
        }
        self.sync_sensor_editor();
    }

    /// Removes a mix sensor's source (the chip's button was used).
    fn remove_mix_source(&mut self, chip_index: usize) {
        let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get_mut(i)) else {
            return;
        };
        if let SensorKind::Mix { sources, .. } = &mut sensor.kind
            && chip_index < sources.len()
        {
            sources.remove(chip_index);
            self.sync_sensor_editor();
            self.after_edit();
        }
    }

    /// The selected point of the curve, removed (a curve keeps at least two points).
    fn remove_point(&mut self) {
        let Some(i) = self.sel_point else { return };
        let points = self.cur_points();
        if let Some(points) = logic::remove_point(&points, i) {
            // The point that took its place stays selected.
            self.sel_point = Some(i.min(points.len() - 1));
            if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
                profile.speed_profile = points;
            }
            self.sync_point_fields();
            self.after_edit();
        }
    }

    /// Another profile on Curves, with the old one's typed values committed first.
    pub fn select_profile(&mut self, k: usize) {
        if k >= self.edit.profiles.len() || k == self.cur_profile {
            return;
        }
        self.commit_numbers(|t| t.page() == Some(Page::Curves));
        self.deletion_block = None;
        self.cur_profile = k;
        self.sync_curves();
    }

    /// Selects a sensor in the list and rebuilds its editor (committing the window field of
    /// the one that had it).
    pub fn select_sensor(&mut self, i: usize) {
        if self.cur_sensor == Some(i) || i >= self.edit.sensors.len() {
            return;
        }
        self.apply_number_target(T::SensorWindow);
        self.deletion_block = None;
        self.cur_sensor = Some(i);
        self.sensor_scroll = 0.0;
        // Bring the row into view.
        let view = self.layout.as_ref().map_or(0.0, |l| l.list_view);
        let mut rows = mdshared_ui::rows::Rows::new(layout::SENSOR_ROW_H, view, self.edit.sensors.len());
        rows.scroll = self.list_scroll;
        self.list_scroll = rows.reveal(i);
        self.sync_sensor_editor();
    }

    fn can_name_curve(&self) -> bool {
        self.profile().is_some_and(|p| {
            logic::curve_users(&self.edit, &p.name).is_empty()
                || self.edit.profiles.iter().filter(|q| q.name == p.name).count() > 1
        })
    }

    fn add_curve(&mut self, duplicate: bool) {
        self.commit_numbers(|t| t.page() == Some(Page::Curves));
        let source = duplicate.then_some(self.cur_profile);
        if let Some(index) = logic::add_curve(&mut self.edit, source) {
            self.cur_profile = index;
            self.sync_all();
        }
    }

    fn delete_curve(&mut self) {
        let Some(profile) = self.profile() else { return };
        let users = logic::curve_users(&self.edit, &profile.name);
        if !users.is_empty() {
            self.deletion_block = Some(format!("Curve used by: {}. Remove assignments first.", users.join(", ")));
            return;
        }
        self.edit.profiles.remove(self.cur_profile);
        self.response_memory.remove(self.cur_profile);
        self.cur_profile = self.cur_profile.min(self.edit.profiles.len().saturating_sub(1));
        self.sync_all();
    }

    /// Start with a CPU time average before applying the chosen sensor type.
    fn add_sensor(&mut self) {
        self.sensor_scroll = 0.0;
        let mut n = self.edit.sensors.len() + 1;
        while self.edit.sensors.iter().any(|s| s.name == format!("Sensor {n}")) {
            n += 1;
        }
        self.edit.sensors.push(CustomSensor {
            name: format!("Sensor {n}"),
            kind: SensorKind::TimeAverage { source: SOURCE_CPU_PACKAGE.to_string(), time_window_seconds: 20 },
        });
        self.cur_sensor = Some(self.edit.sensors.len() - 1);
        self.sync_all();
        // The list shows its end, where the new sensor is (the layout keeps the offset within
        // the list).
        self.list_scroll = f32::MAX;
    }

    /// The selected sensor, removed.
    fn remove_sensor(&mut self) {
        if let Some(i) = self.cur_sensor
            && i < self.edit.sensors.len()
        {
            let users = logic::sensor_users(&self.edit, i);
            if !users.is_empty() {
                self.deletion_block = Some(format!("Sensor used by: {}. Change inputs first.", users.join(", ")));
                return;
            }
            self.sensor_scroll = 0.0;
            let removed = self.edit.sensors.remove(i);
            self.edit.tray_sensors.retain(|pin| pin.source != removed.name);
            self.cur_sensor = if self.edit.sensors.is_empty() {
                None
            } else {
                Some(i.min(self.edit.sensors.len() - 1))
            };
            self.sync_all();
        }
    }

    /// Goes to a page, committing the number fields of the one it leaves.
    pub fn go_to_page(&mut self, page: Page) {
        self.close_configurations();
        if page == self.page {
            return;
        }
        self.deletion_block = None;
        if self.organizing {
            self.organizing = false;
            self.group_color = None;
            self.fan_drag = None;
            self.fan_motion = None;
            self.sync_channels();
        }
        self.start_stop = false;
        self.measure.open = false;
        let leaving = self.page;
        self.commit_numbers(|t| t.page() == Some(leaving));
        self.wizard = None;
        self.dds[T::SetupProfile.dd_slot().unwrap()].close();
        self.page = page;
        self.history.reset_motion();
        if page == Page::Settings { self.settings.signin_refresh = true; }
        if leaving == Page::Sensors {
            self.tray_picker = Default::default();
            self.history.cancel_press();
            self.source.poll_history(None, &mut self.history.data);
            self.history.invalidate();
        }
        if page == Page::Sensors {
            self.poll_history();
        }
        self.hover = None;
        self.rail.set_selected(page.index() as u32);
    }

    /// Opens Curves on a profile.
    pub fn show_profile(&mut self, k: usize) {
        if k >= self.edit.profiles.len() {
            return;
        }
        self.go_to_page(Page::Curves);
        self.cur_profile = k;
        self.sync_curves();
    }

    /// The row of a driven fan opens that fan's profile: the one the engine runs it with.
    fn open_fan_profile(&mut self, channel: usize) {
        let profile = [&self.saved, &self.edit].into_iter()
            .find_map(|cfg| cfg.profile_for(logic::channel_of(cfg, channel)?).cloned());
        if let Some(k) = profile.and_then(|name| self.edit.profiles.iter().position(|p| p.name == name)) {
            self.show_profile(k);
        }
    }

    /// Commits the typed text of the number fields `of` names (the keyboard is leaving them).
    fn commit_numbers(&mut self, of: impl Fn(T) -> bool) {
        for t in NUMBERS {
            if of(t) {
                self.apply_number_target(t);
            }
        }
    }

    // ---- the engine ---------------------------------------------------------------------------

    /// Sends a command to the engine and notes that it is waiting for an answer.
    fn send(&mut self, command: Command, now: Instant) {
        self.engine_error = self.source.command(command).err();
        let sent = self.engine_error.is_none().then_some(now);
        match command {
            Command::Identify(channel) => self.identify_sent[usize::from(channel)] = sent,
            Command::Pause => self.pause_sent = sent,
            Command::Resume => self.resume_sent = sent,
            Command::Hold(..) => {}
        }
    }

    /// The banner's action.
    fn banner_action(&mut self, now: Instant) -> Effect {
        let Some(action) = self.overview.banner.as_ref().and_then(|bar| bar.action.as_ref()) else {
            return Effect::None;
        };
        match action.what {
            BannerAction::StartEngine => Effect::StartEngine,
            BannerAction::Resume => {
                if self.resume_sent.is_none() {
                    self.send(Command::Resume, now);
                    self.rebuild_overview();
                }
                Effect::None
            }
            BannerAction::ShowProfile(k) => {
                self.show_profile(k);
                Effect::None
            }
            BannerAction::ShowStalled(index) => {
                self.go_to_page(Page::Fans);
                self.fan_scroll = fan_order::order(&self.edit, self.headers().len()).iter()
                    .position(|&i|i==index).unwrap_or(0);
                Effect::None
            }
        }
    }

    /// Runs the engine's task on a thread of its own: `schtasks` can take a moment, and the
    /// window must not wait for it. The answer comes back as a [`Message`].
    fn start_engine(&mut self, proxy: mdshared_ui::host::Proxy<Message>) {
        self.starting = true;
        self.start_error = None;
        std::thread::spawn(move || {
            let _ = proxy.send(Message::Started(engine::start()));
        });
        self.rebuild_overview();
    }

    fn board_name(&self) -> &str {
        self.status.as_ref().map(StatusBlock::board_name)
            .filter(|name| !name.is_empty()).unwrap_or(&self.board.name)
    }

    fn description(&self) -> Option<&'static BoardDescription> {
        self.status.as_ref().filter(|status| status.channel_count() > 0)
            .map_or(self.board.description, |status| by_name(status.board_name()))
    }

    fn headers(&self) -> &'static [Header] {
        let headers = self.description().map_or(&[][..], |board| board.headers);
        let count = self.status.as_ref().filter(|s| s.channel_count() > 0)
            .map_or(headers.len(), |s| s.channel_count().min(headers.len()));
        &headers[..count.min(CHANNEL_COUNT)]
    }

    fn scroll_headers(&mut self, layout: &Layout, delta: isize) -> bool {
        let count = self.headers().len();
        let (scroll, visible) = match self.page {
            Page::Fans => (&mut self.fan_scroll, &layout.f_visible),
            Page::Overview => (&mut self.overview_scroll, &layout.overview_visible),
            _ => return false,
        };
        let next = visible.start.saturating_add_signed(delta).min(count.saturating_sub(visible.len()));
        if next == *scroll {
            return false;
        }
        *scroll = next;
        true
    }

    /// Settings is the surface on screen: its page is selected and Configurations does not
    /// cover it (the layout then has no Settings areas to scroll against).
    fn settings_shown(&self) -> bool {
        self.page == Page::Settings && !self.configurations_open()
    }

    /// The wheel over Settings: scrolls it by `dy` when it is the visible surface and the pointer
    /// is over its cards; whether it moved.
    fn wheel_settings(&mut self, layout: &Layout, dy: f32) -> bool {
        self.settings_shown()
            && self.pointer.is_some_and(|(x, y)| layout.window_settings.view.contains(x, y))
            && self.scroll_settings(layout, -dy)
    }

    /// Page Up (`down` false) or Page Down on Settings: `None` when Settings is not the visible
    /// surface, otherwise whether it moved.
    fn page_settings(&mut self, layout: &Layout, down: bool) -> Option<bool> {
        if !self.settings_shown() {
            return None;
        }
        let page = layout.window_settings.view.h * 0.8;
        Some(self.scroll_settings(layout, if down { page } else { -page }))
    }

    /// Whether a key may activate the focused button `t`: the target is still enabled in the
    /// last layout. Scrolling moves Settings' controls before the next frame settles focus, so a
    /// control scrolled out of view must not be activated from the keyboard meanwhile.
    fn key_may_activate(&self, t: T, layout: Option<&Layout>) -> bool {
        layout.is_none_or(|layout| layout.rect_of(t).is_none() || self.enabled(t, layout))
    }

    /// Scrolls Settings by `delta` pixels within what its cards need; whether it moved.
    fn scroll_settings(&mut self, layout: &Layout, delta: f32) -> bool {
        let max = layout.window_settings.max_scroll;
        let next = (self.settings.scroll.min(max) + delta).clamp(0.0, max);
        if (next - self.settings.scroll).abs() < 0.5 {
            return false;
        }
        self.settings.scroll = next;
        true
    }

    fn board_heading(&self) -> String {
        match self.description() {
            Some(board) => format!("{} · {}", board.name, board.chip),
            None => self.board_name().to_owned(),
        }
    }

    /// The engine's status acknowledges the saved configuration: its settings under its name.
    fn saved_accepted(&self) -> bool {
        self.configurations.as_ref().is_some_and(|m| {
            self.status.as_ref().is_some_and(|s| logic::engine_accepted(s.config_revision, m.revision, m.current.as_str()))
        })
    }

    /// Builds the Overview's model from the config the engine runs and its status.
    fn rebuild_overview(&mut self) {
        self.rebuild_overview_at(logic::unix_now_ms());
    }

    fn rebuild_overview_at(&mut self, now_ms: u64) {
        self.view = logic::engine_view(self.status.as_ref(), now_ms, self.saved.poll_interval_ms);
        if let Some(error) = self.source.error() {
            self.view = EngineView::Failed(error.to_owned());
        } else if self.description().is_none() && !matches!(self.view, EngineView::Failed(_)) {
            self.view = EngineView::Failed(unsupported_board(self.board_name()));
        }
        let live = logic::Live {
            config: &self.saved,
            headers: self.headers(),
            status: self.status.as_ref(),
            watch: &self.watch,
            view: &self.view,
            now_ms,
            start_error: self.start_error.as_deref(),
            starting: self.starting,
            pausing: self.pause_sent.is_some(),
            resuming: self.resume_sent.is_some(),
            unconfirmed: self.configurations.as_ref().is_some_and(|m| m.revision != 0) && !self.saved_accepted(),
            hand_back: self.hand_back.as_ref().map(|(record, _)| record.as_ref().copied().map_err(String::as_str)),
        };
        self.overview = logic::overview(&live, &mut self.hist);
    }

    /// The edited profile's sensor and its reading now, as the graph's marker and the input's
    /// line show them.
    fn live_input(&self) -> (String, f32) {
        let sensor = self.profile().map(|p| p.sensor.clone()).unwrap_or_default();
        let temp = match self.status.as_ref().filter(|_| self.view.alive()) {
            Some(block) => logic::sensor_value(block, &sensor),
            None => f32::NAN,
        };
        (self.sensor_label(&sensor), temp)
    }

    /// The reading of the edited profile's sensor now; NaN when there is none.
    fn live_temp(&self) -> f32 {
        self.live_input().1
    }

    /// The duty the engine writes now to the first fan the edited profile drives; `None` when
    /// it drives none, or the engine is not driving.
    fn live_applied(&self) -> Option<f32> {
        let name = self.profile()?.name.clone();
        let block = self.status.as_ref().filter(|_| self.view.controlling())?;
        let channel = (0..block.channel_count()).find(|&i| {
            logic::channel_of(&self.saved, i).is_some_and(|c| self.saved.profile_for(c).map(String::as_str) == Some(name.as_str()))
        })?;
        let status = &block.channels[channel];
        (status.controlled == 1 && status.applied_duty.is_finite()).then_some(status.applied_duty)
    }

    /// The duty the graph's marker shows: what the engine writes, or for a profile nothing is
    /// driven by yet, what the edited curve gives at the live temperature.
    fn live_duty(&self) -> f32 {
        self.live_applied()
            .unwrap_or_else(|| logic::duty_at(&self.cur_points(), self.live_temp()))
    }

    /// The headers Identify is offered for: the ones the engine drives, or with no engine the
    /// ones the saved config gives a profile.
    pub fn driven_headers(&self) -> Vec<bool> {
        (0..self.headers().len())
            .map(|i| match self.status.as_ref().filter(|_| self.view.alive()) {
                Some(block) => block.channels[i].controlled == 1,
                None => logic::channel_of(&self.saved, i).is_some_and(|c| self.saved.profile_for(c).is_some()),
            })
            .collect()
    }

    /// Whether Identify may be used now: the engine is driving the fans.
    pub fn identify_enabled(&self) -> bool {
        self.view.controlling()
    }

    /// The selected sensor's note: what it is for.
    pub fn sensor_note(&self) -> String {
        self.cur_sensor.and_then(|i| logic::sensor_note(&self.edit, i)).unwrap_or_default()
    }

    // ---- apply / revert -----------------------------------------------------------------------

    fn do_apply(&mut self) {
        if !logic::apply_enabled(&self.pending) {
            return; // inert while there is nothing to apply: a greyed Apply never writes
        }
        match self.edit.validate_for_board(self.description()) {
            Ok(()) => {
                let result = self.save_configuration();
                match result {
                    Ok(conflict) => {
                        self.saved = self.edit.clone();
                        self.source.preview(&self.saved);
                        self.errors = conflict.into_iter().collect();
                        self.fresh = false;
                        self.load_error = None;
                    }
                    Err(e) => self.errors = vec![format!("saving failed: {e}")],
                }
            }
            Err(errors) => self.errors = errors,
        }
        self.after_edit();
    }

    fn do_revert(&mut self) {
        self.edit = self.saved.clone();
        self.errors.clear();
        self.cur_sensor = self.cur_sensor.min(self.edit.sensors.len().checked_sub(1));
        self.list_scroll = 0.0;
        self.sensor_scroll = 0.0;
        // The remembered responses belonged to the discarded edits.
        self.response_memory = logic::ResponseMemory::default();
        self.sync_all();
    }

    // ---- focus --------------------------------------------------------------------------------

    /// Puts the keyboard on `target`, committing a number field that loses it and updating the
    /// rail's own keyboard focus.
    fn set_focus(&mut self, cx: &mut Cx<'_, Message>, target: Option<T>) {
        let old = self.focus.focused();
        if old == target {
            return;
        }
        if let Some(old) = old
            && old.is_number()
        {
            self.apply_number_target(old);
        }
        self.wheel_rem = 0.0;
        if old == Some(T::Rail) {
            self.rail.focus(None);
        }
        match target {
            Some(T::Rail) => {
                self.focus.focus(T::Rail);
                self.rail.enter();
            }
            Some(t) => {
                self.focus.focus(t);
            }
            None => self.focus.blur(),
        }
        self.update_ime(cx);
    }

    fn update_ime(&mut self, cx: &mut Cx<'_, Message>) {
        let area = self.focus.focused().and_then(|t| self.text_surface_rect(t));
        cx.set_ime_focus(area);
    }

    /// The rectangle an input method composes into, for the focused text surface.
    fn text_surface_rect(&self, t: T) -> Option<Rect> {
        if !(t.is_number() || t.is_text()) {
            return None;
        }
        self.layout.as_ref()?.rect_of(t).filter(|r| r.w > 0.0)
    }

    /// Commits the number field `t` names and stores its value in the edit config.
    fn apply_number_target(&mut self, t: T) {
        let Some(slot) = t.num_slot() else { return };
        if let number::Outcome::Changed(v) = self.nums[slot].nf.commit() {
            self.store_number(t, v);
        }
    }

    // ---- events -------------------------------------------------------------------------------

    /// Lets go of every press the window holds, without acting (rule 2).
    fn let_go(&mut self) {
        self.hold_end();
        self.fan_drag = None;
        self.fan_motion = None;
        self.drag = None;
        self.text_press = None;
        self.wheel_rem = 0.0;
        self.history.cancel_press();
        let mut holders: Vec<&mut dyn press::LetGo> = vec![&mut self.pressed, &mut self.rail];
        for chip in &mut self.chips {
            holders.push(chip);
        }
        for num in &mut self.nums {
            holders.push(&mut num.nf);
            holders.push(&mut num.input);
        }
        for text in &mut self.texts {
            holders.push(&mut text.input);
        }
        for dd in &mut self.dds {
            holders.push(dd);
        }
        press::let_go_all(&mut holders);
    }

    /// Whether a target can be interacted with right now: drawn (positive width) and enabled.
    fn enabled(&self, t: T, layout: &Layout) -> bool {
        let Some(r) = layout.rect_of(t) else { return false };
        if r.w <= 0.0 || r.h <= 0.0 {
            return false;
        }
        match t {
            T::SensorName | T::SensorKind | T::SensorSource | T::MixFn | T::SensorWindow | T::ChipSource(_) => {
                r.y >= layout.s_body.y && r.bottom() <= layout.s_body.bottom()
            }
            T::HistorySeries => self.history.data.names().is_some(),
            T::Pause => !self.overview.pausing,
            T::ConfigList => !self.dds[T::ConfigList.dd_slot().unwrap()].options().is_empty(),
            T::BannerAction => !self.starting && self.resume_sent.is_none(),
            T::FanRow(i) => self.overview.rows.get(i).is_some_and(|row| row.clickable),
            T::AddCurve => self.edit.profiles.len() < 128,
            T::DuplicateCurve => self.profile().is_some() && self.edit.profiles.len() < 128,
            T::DeleteCurve => self.profile().is_some(),
            T::AddSensor => self.edit.sensors.len() < 128,
            T::RemovePoint => self.cur_points().len() > 2,
            T::RemoveSensor => self.cur_sensor.is_some(),
            T::AddSource => !self.dds[5].options().is_empty()
                && r.y >= layout.s_body.y && r.bottom() <= layout.s_body.bottom(),
            T::ChanName(i) if self.organizing => self.edit.fan_group(i).is_some(),
            T::ChanName(i) | T::ChanMin(i) | T::StartDuty(i) | T::StartDuration(i) | T::StopDuty(i) => {
                logic::channel_of(&self.edit, usize::from(i)).is_some_and(|c| self.edit.profile_for(c).is_some())
            }
            T::NoTach(i) => self.headers().get(usize::from(i)).is_some_and(|header| header.has_tach),
            T::Identify(i) => {
                self.identify_enabled()
                    && !self.identify_busy()
                    && !self.measuring()
                    && !self.tuning_fans()
                    && usize::from(i) < self.headers().len()
            }
            T::Measure | T::MeasureAll | T::MeasureFan(_) | T::UseMeasured => self.measure_enabled(t),
            T::SetupPrimary => !matches!(self.wizard.as_ref().map(|wizard| wizard.step), Some(crate::wizard::Step::Ready))
                || (self.identify_enabled() && !self.identify_busy() && !self.measuring() && !self.tuning_fans()),
            T::SetupCaseFan => self.wizard.as_ref().is_some_and(|w| w.dual_purpose() && matches!(w.step, crate::wizard::Step::Assign { .. })),
            T::SetupTach => self.wizard.as_ref().is_some_and(|wizard| wizard.headers[wizard.index].has_tach),
            T::ConfigSwitch | T::ConfigNew | T::ConfigRename | T::ConfigDelete => self.configuration_action_enabled(t),
            T::Tune(action) => self.tune_enabled(action),
            T::TuneFans(action) => self.tune_fans_enabled(action),
            T::Apply | T::Revert => !self.pending.is_empty(),
            t if t.page() == Some(Page::Settings) && self.page == Page::Settings => {
                layout.window_settings.shows(r) && self.settings_enabled(t)
            }
            _ => self.settings_enabled(t),
        }
    }

    /// Routes the visible page's widgets: drop-downs first (an open list takes everything), then
    /// number fields, text fields and mix chips. Lost presses reach every drop-down and field
    /// input of every page first (rule 2).
    fn route_widgets(&mut self, cx: &mut Cx<'_, Message>, layout: &Layout, e: &Event) -> bool {
        if press::is_lost(e) {
            self.route_lost(cx, layout, e);
        }
        if self.page == Page::Sensors && self.tray_picker.is_open() {
            return tray_settings::event(self, cx, layout, e);
        }
        if self.page == Page::Sensors && self.history.menu.is_some() {
            return history::series_event(self, cx, layout, e);
        }
        if let Some(picker) = &mut self.group_color {
            use mdshared_ui::colour_picker::Confirmation;
            let id = picker.source;
            let (w,h) = cx.size();
            let answer = picker.event(layout.swatch[id as usize], Rect::new(0.,0.,w,h), e);
            if let Confirmation::Applied([r,g,b]) = answer
                && let Some(group) = self.edit.fan_layout.iter_mut().find(|g| g.name.is_some() && g.members.contains(&id)) {
                group.color = Some(format!("#{r:02X}{g:02X}{b:02X}"));
                self.after_edit();
            }
            if !matches!(answer, Confirmation::Open) {
                self.group_color = None;
                cx.forget_click();
            }
            cx.request_redraw_all();
            return !matches!(e, Event::Focus(_) | Event::Scale(_) | Event::PressLost { .. });
        }
        // An open drop-down takes the event before anything else, so a press or wheel over its
        // list never reaches a control under it (rule 5).
        // A group menu can extend over earlier rows. Give it first refusal.
        let mut targets = DROPDOWNS;
        if self.page == Page::Fans
            && let Some(open) = self.dds.iter().position(Dropdown::is_open)
        {
            targets.swap(0, open);
        }
        for t in targets {
            if !self.widget_on_page(t) {
                continue;
            }
            let Some(slot) = t.dd_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            if !(self.dds[slot].is_open() || (r.w > 0.0 && self.enabled(t, layout))) {
                continue;
            }
            let focused = self.focus.is_focused(t);
            let was_open = self.dds[slot].is_open();
            let outcome = self.dds[slot].input_event(cx, r, focused, e);
            if was_open && !self.dds[slot].is_open() && outcome.taken() {
                cx.forget_click();
            }
            match outcome {
                InputOutcome::Unused => {}
                InputOutcome::Focus => {
                    self.set_focus(cx, Some(t));
                    return true;
                }
                InputOutcome::Chosen(choice) => {
                    self.set_focus(cx, Some(t));
                    self.choose(t, choice);
                    if let T::FanGroup(id) = t
                        && self.focus.is_focused(T::ChanName(id)) {
                        let count = self.headers().len();
                        let order = fan_order::order(&self.edit, count);
                        if let Some(pos) = order[..count].iter().position(|&i| i == usize::from(id)) {
                            let visible = layout.f_visible.len().max(1);
                            self.fan_scroll = self.fan_scroll.min(pos).max((pos+1).saturating_sub(visible));
                        }
                    }
                    cx.request_redraw_all();
                    return true;
                }
                _ => return true,
            }
        }
        if self.page == Page::Sensors && tray_settings::event(self, cx, layout, e) {
            return true;
        }
        if self.page == Page::Sensors && history::series_event(self, cx, layout, e) {
            return true;
        }
        // The visible number fields.
        for t in NUMBERS {
            if t.page() != Some(self.page) || !self.enabled(t, layout) {
                continue;
            }
            let r = layout.rect_of(t).unwrap_or_default();
            if let Some(v) = self.number_event(cx, t, r, e) {
                self.store_number(t, v);
                cx.request_redraw_all();
                return true;
            }
        }
        // The visible text fields.
        for t in TEXTS {
            if !self.widget_on_page(t) || !self.enabled(t, layout) {
                continue;
            }
            let Some(slot) = t.text_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            let focused = self.focus.is_focused(t);
            let outcome = {
                let text = &mut self.texts[slot];
                text.field.on_event(cx, &mut text.input, r, focused, e)
            };
            match outcome {
                FieldOutcome::Focus => {
                    self.set_focus(cx, Some(t));
                    return true;
                }
                FieldOutcome::Edited => {
                    self.store_text(t);
                    cx.request_redraw_all();
                    return true;
                }
                _ if outcome.taken() => return true,
                _ => {}
            }
        }
        // The mix sources' chips on the Sensors page.
        if self.page == Page::Sensors && self.sensor_is_mix() {
            match e {
                Event::Press { x, y, button: MouseButton::Left, .. } => {
                    for (i, r) in layout.s_chips.iter().enumerate() {
                        if self.enabled(T::ChipSource(i), layout)
                            && self.chips.get_mut(i).is_some_and(|chip| chip.press(*r, *x, *y))
                        {
                            cx.request_redraw(r.inset(-2.0));
                            return true;
                        }
                    }
                }
                Event::Release { x, y, button: MouseButton::Left, .. } => {
                    for (i, r) in layout.s_chips.iter().enumerate() {
                        if self.chips.get_mut(i).is_some_and(|chip| chip.release(*r, *x, *y)) {
                            self.remove_mix_source(i);
                            cx.request_redraw_all();
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// The lost-press route: every drop-down and field input of every page, drawn or not.
    fn route_lost(&mut self, cx: &mut Cx<'_, Message>, layout: &Layout, e: &Event) {
        let scale = cx.scale();
        for t in DROPDOWNS {
            let Some(slot) = t.dd_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            self.dds[slot].input_event(cx, r, false, e);
        }
        for t in TEXTS {
            let Some(slot) = t.text_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            let text = &mut self.texts[slot];
            let area = text.field.input_area(r, scale);
            text.input.on_event(cx, text.field.field_mut(), area, false, e);
        }
        for t in NUMBERS {
            let Some(slot) = t.num_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            let num = &mut self.nums[slot];
            let area = num.nf.input_area(r, scale);
            num.input.on_event(cx, num.nf.field_mut(), area, false, e);
        }
    }

    /// One number field's whole event route. `Some(v)`: the value committed to `v`.
    fn number_event(&mut self, cx: &mut Cx<'_, Message>, t: T, r: Rect, e: &Event) -> Option<f64> {
        let slot = t.num_slot()?;
        let scale = cx.scale();
        let focused = self.focus.is_focused(t);
        let wheel_notches = if let Event::Wheel { dy, .. } = e
            && focused
        {
            let (whole, rest) = logic::wheel_notches(*dy, self.wheel_rem);
            self.wheel_rem = rest;
            Some(whole)
        } else {
            None
        };
        let was_text = self.text_press == Some(t);
        enum Act {
            None,
            Value(f64),
            Redraw,
            Focus,
            TextEnd,
        }
        let act = {
            let num = &mut self.nums[slot];
            let (nf, input) = (&mut num.nf, &mut num.input);
            if input.menu_open() {
                let area = nf.input_area(r, scale);
                input.on_event(cx, nf.field_mut(), area, true, e);
                return None;
            }
            match e {
                Event::Key(k) if focused => {
                    let name = k.name.as_ref()?;
                    match nf.key(name, k.mods, k.text.as_deref(), true, k.repeat) {
                        number::Outcome::Unused => return None,
                        number::Outcome::Changed(v) => Act::Value(v),
                        _ => Act::Redraw,
                    }
                }
                Event::Press { x, y, button: MouseButton::Left, .. } => {
                    let (hit, outcome) = nf.press(r, *x, *y);
                    match outcome {
                        number::Outcome::Changed(v) => Act::Value(v),
                        _ if hit == number::Hit::Text => {
                            let area = nf.input_area(r, scale);
                            if input.on_event(cx, nf.field_mut(), area, true, e) == FieldOutcome::Focus {
                                Act::Focus
                            } else {
                                Act::None
                            }
                        }
                        _ if hit != number::Hit::Outside => Act::Redraw,
                        _ => Act::None,
                    }
                }
                Event::Press { button: MouseButton::Right, .. } | Event::MenuKey { .. } if focused => {
                    let area = nf.input_area(r, scale);
                    input.on_event(cx, nf.field_mut(), area, true, e);
                    Act::None
                }
                Event::Release { button: MouseButton::Left, .. } => {
                    let released = nf.release();
                    if was_text {
                        let area = nf.input_area(r, scale);
                        if input.on_event(cx, nf.field_mut(), area, true, e).taken() || released {
                            Act::TextEnd
                        } else {
                            Act::None
                        }
                    } else if released {
                        Act::Redraw
                    } else {
                        Act::None
                    }
                }
                Event::Wheel { .. } if focused => match wheel_notches {
                    Some(n) if n != 0.0 => match nf.wheel(n) {
                        number::Outcome::Changed(v) => Act::Value(v),
                        number::Outcome::Unused => Act::None,
                        _ => Act::Redraw,
                    },
                    _ => Act::None,
                },
                Event::Text(_) | Event::Preedit(_) if focused => {
                    let area = nf.input_area(r, scale);
                    input.on_event(cx, nf.field_mut(), area, true, e);
                    Act::None
                }
                _ => Act::None,
            }
        };
        match act {
            Act::None => None,
            Act::Value(v) => Some(v),
            Act::Redraw => {
                cx.request_redraw(r.inset(-4.0));
                None
            }
            Act::Focus => {
                self.set_focus(cx, Some(t));
                self.text_press = Some(t);
                cx.request_redraw(r.inset(-4.0));
                None
            }
            Act::TextEnd => {
                self.text_press = None;
                cx.request_redraw(r.inset(-4.0));
                None
            }
        }
    }

    /// The graph: press selects and drags, double click adds a point, right click or Delete
    /// removes one.
    fn graph_event(&mut self, cx: &mut Cx<'_, Message>, layout: &Layout, e: &Event) -> bool {
        if !self.profile().is_some_and(|p| p.curve.is_graph()) { return false; }
        let points = self.cur_points();
        let (plot, (lo, hi)) = (layout.plot, layout.axis);
        match e {
            Event::Press { x, y, button: MouseButton::Left, clicks, .. } if plot.contains(*x, *y) => {
                self.set_focus(cx, Some(T::Graph));
                self.focus.pointer_used();
                let hit = logic::point_at_in(&points, plot, *x, *y, lo, hi);
                if hit.is_none() && *clicks == 2 {
                    // Clamped to the field's own range, not the drawn axis: a point outside it
                    // widens the axis on the next frame instead of being pulled into it. A
                    // profile with no points (or none at all) has no graph to add to.
                    if let Some((index, point)) = logic::insert_point_in(
                        &points,
                        logic::temp_of_x_in(*x, plot, lo, hi),
                        logic::duty_of_y(*y, plot),
                        logic::TEMP_FIELD_MIN,
                        logic::TEMP_FIELD_MAX,
                    ) && let Some(profile) = self.edit.profiles.get_mut(self.cur_profile)
                    {
                        profile.speed_profile.insert(index, point);
                        self.sel_point = Some(index);
                        self.sync_point_fields();
                        self.after_edit();
                        cx.request_redraw_all();
                    }
                } else {
                    if let Some(i) = hit {
                        self.sel_point = Some(i);
                        self.sync_point_fields();
                    }
                    self.drag = hit;
                    cx.request_redraw(layout.plot_card);
                }
                true
            }
            Event::Press { x, y, button: MouseButton::Right, .. } => {
                if let Some(i) = logic::point_at_in(&points, plot, *x, *y, lo, hi) {
                    self.sel_point = Some(i);
                    self.remove_point();
                    cx.request_redraw_all();
                    true
                } else {
                    false
                }
            }
            Event::PointerMove { x, y } => {
                let over = logic::point_at_in(&points, plot, *x, *y, lo, hi);
                if let Some(i) = self.drag {
                    let moved = logic::drag_point_in(
                        &points,
                        i,
                        logic::temp_of_x_in(*x, plot, lo, hi),
                        logic::duty_of_y(*y, plot),
                        logic::TEMP_FIELD_MIN,
                        logic::TEMP_FIELD_MAX,
                    );
                    let changed = self
                        .edit
                        .profiles
                        .get_mut(self.cur_profile)
                        .and_then(|p| p.speed_profile.get_mut(i))
                        .is_some_and(|slot| {
                            let was = *slot != moved;
                            *slot = moved;
                            was
                        });
                    if changed {
                        self.sync_point_fields();
                        self.after_edit();
                        cx.request_redraw(layout.plot_card);
                        cx.request_redraw(layout.footer);
                        cx.request_redraw(layout.rail);
                    }
                    return true;
                }
                if self.hover_point != over {
                    self.hover_point = over;
                    cx.request_redraw(layout.plot);
                }
                false
            }
            Event::Release { button: MouseButton::Left, .. } => {
                if self.drag.take().is_some() {
                    cx.request_redraw(layout.plot_card);
                    true
                } else {
                    false
                }
            }
            Event::Key(k)
                if self.focus.is_focused(T::Graph)
                    && !k.repeat
                    && k.name == Some(KeyName::Delete)
                    && !k.mods.ctrl
                    && !k.mods.alt
                    && !k.mods.control =>
            {
                self.focus.key_used();
                self.remove_point();
                cx.request_redraw_all();
                true
            }
            Event::MenuKey { .. } if self.focus.is_focused(T::Graph) => {
                self.remove_point();
                cx.request_redraw_all();
                true
            }
            _ => false,
        }
    }

    // ---- hit testing --------------------------------------------------------------------------

    /// The plain pointer target under `(x, y)`: caption buttons, page buttons, profile picker,
    /// rows, footer buttons. (The rail, drop-downs, fields, chips and graph route themselves.)
    fn plain_target(&self, layout: &Layout, x: f32, y: f32) -> Option<T> {
        if !chrome::NATIVE_FRAME {
            let rects = ui::caption_rects(layout.w);
            for (r, cap) in rects.into_iter().zip([Cap::Close, Cap::Max, Cap::Min]) {
                if r.contains(x, y) {
                    return Some(T::Caption(cap));
                }
            }
        }
        let check = |t: T| (self.enabled(t, layout) && layout.rect_of(t).is_some_and(|r| r.contains(x, y))).then_some(t);
        if self.configurations_open() {
            return layout.configurations.targets().filter(|t| t.is_button()).find_map(check);
        }
        if self.page == Page::Fans && self.wizard.is_some() {
            return [T::SetupPrimary, T::SetupNo, T::SetupCancel, T::SetupTach, T::SetupCaseFan].into_iter().find_map(check);
        }
        if let Some(hit) = [T::StartStop, T::OrganizeFans, T::FindFans, T::Measure, T::MeasureAll, T::UseMeasured].into_iter().find_map(check) {
            return Some(hit);
        }
        if self.page.edits() {
            for t in [T::Apply, T::Revert] {
                if let Some(hit) = check(t) {
                    return Some(hit);
                }
            }
        }
        match self.page {
            Page::Overview => {
                for t in [T::Pause, T::BannerAction] {
                    if let Some(hit) = check(t) {
                        return Some(hit);
                    }
                }
                for i in layout.overview_visible.clone().map(|pos|layout.order[pos]) {
                    if let Some(hit) = check(T::FanRow(i)) {
                        return Some(hit);
                    }
                }
            }
            Page::Curves => {
                if let Some(i) = mdshared_ui::segments::selector_at(&layout.segs, x, y) {
                    return Some(T::Profile(i));
                }
                for t in [T::AddCurve, T::DuplicateCurve, T::DeleteCurve, T::RemovePoint] {
                    if let Some(hit) = check(t) { return Some(hit); }
                }
                if let Some(hit) = check(T::NvidiaFans).or_else(|| check(T::LimitCheck)) {
                    return Some(hit);
                }
            }
            Page::Sensors => {
                for t in [T::TraySettings, T::AddSensor, T::RemoveSensor, T::HistoryLegend, T::HistorySeries] {
                    if let Some(hit) = check(t) {
                        return Some(hit);
                    }
                }
                if layout.list_rows.contains(x, y) {
                    let mut rows = mdshared_ui::rows::Rows::new(
                        layout::SENSOR_ROW_H,
                        layout.list_view,
                        self.edit.sensors.len(),
                    );
                    rows.scroll = rows.clamp_scroll(self.list_scroll);
                    if let Some(i) = rows.row_at(layout.list_rows, x, y) {
                        return Some(T::SensorRow(i));
                    }
                }
            }
            Page::Fans => {
                for i in layout.f_visible.clone().map(|pos|layout.order[pos]) {
                    if let Some(hit) = check(T::MoveFan(i as u8)).or_else(|| check(T::GroupColor(i as u8))) {
                        return Some(hit);
                    }
                    if let Some(hit) = check(T::Identify(i as u8)).or_else(|| check(T::NoTach(i as u8))).or_else(|| check(T::MeasureFan(i as u8))) {
                        return Some(hit);
                    }
                }
            }
            Page::Settings => return settings::TARGETS.into_iter().filter(|t| t.is_button()).find_map(check),
        }
        None
    }

    /// Which part of a visible number field the pointer is over.
    fn hover_number(&self, layout: &Layout, x: f32, y: f32) -> Option<(T, number::Hit)> {
        for t in NUMBERS {
            if t.page() != Some(self.page) || !self.enabled(t, layout) {
                continue;
            }
            let r = layout.rect_of(t).unwrap_or_default();
            if r.contains(x, y) {
                return Some((t, self.nums[t.num_slot()?].nf.hit(r, x, y)));
            }
        }
        None
    }

    /// What pointer shape belongs at `(x, y)` now.
    fn want_cursor(&self, layout: &Layout, x: f32, y: f32) -> mdshared_ui::cursor::Cursor {
        use mdshared_ui::cursor::Cursor;
        if self.drag.is_some() || self.hover_point.is_some() {
            return Cursor::Hand;
        }
        if let Some((_, hit)) = self.hover_number(layout, x, y) {
            return if hit == number::Hit::Text { Cursor::Text } else { Cursor::Hand };
        }
        for t in TEXTS {
            if self.widget_on_page(t)
                && self.enabled(t, layout)
                && let Some(r) = layout.rect_of(t)
                && r.contains(x, y)
            {
                let clear = self.texts[t.text_slot().unwrap_or(0)].field.clear_rect(r);
                return if clear.is_some_and(|c| c.contains(x, y)) { Cursor::Hand } else { Cursor::Text };
            }
        }
        if self.hover.is_some() || self.rail.hovered().is_some() {
            return Cursor::Hand;
        }
        Cursor::Default
    }

    /// Acts on a button, a row, a profile tab or a caption button.
    fn activate(&mut self, cx: &mut Cx<'_, Message>, t: T) {
        match t {
            T::Caption(Cap::Close) => self.request_close(cx),
            T::Caption(Cap::Max) => cx.toggle_maximize(),
            T::Caption(Cap::Min) => cx.minimize(),
            T::Pause => {
                if self.pause_sent.is_none() {
                    self.send(Command::Pause, cx.now());
                    self.rebuild_overview();
                    cx.request_redraw_all();
                }
            }
            T::BannerAction => {
                if self.banner_action(cx.now()) == Effect::StartEngine {
                    self.start_engine(cx.proxy());
                }
                cx.request_redraw_all();
            }
            T::FanRow(i) => {
                self.open_fan_profile(i);
                cx.request_redraw_all();
            }
            T::Profile(k) => {
                self.select_profile(k);
                cx.request_redraw_all();
            }
            T::Import => self.begin_import(cx),
            T::DuplicateCurve => {
                self.add_curve(true);
                cx.request_redraw_all();
            }
            T::DeleteCurve => {
                self.delete_curve();
                cx.request_redraw_all();
            }
            T::RemovePoint => {
                self.remove_point();
                cx.request_redraw_all();
            }
            T::HistoryLegend => {
                if let Some(layout) = &self.layout && layout.history_legend.w > 0.0 {
                    let pages = self.history.series_count().div_ceil(layout.history_legend_columns).max(1);
                    self.history.legend_page = (self.history.legend_page.min(pages - 1) + 1) % pages;
                    cx.request_redraw(layout.history_card);
                }
            }
            T::NvidiaFans => {
                if let Some(profile) = self.profile()
                    && profile.sensor == fanctl_core::config::SOURCE_GPU_CORE
                {
                    self.edit.nvidia_profile = (self.edit.nvidia_profile.as_ref() != Some(&profile.name))
                        .then(|| profile.name.clone());
                    self.after_edit();
                    cx.request_redraw_all();
                }
            }
            T::LimitCheck => {
                let on = !self.cur_response().is_some_and(|response| response.at_limits);
                self.edit_response(|f| logic::set_at_limits(f, on));
                self.after_edit();
                cx.request_redraw_all();
            }
            T::SensorRow(i) => {
                self.select_sensor(i);
                cx.request_redraw_all();
            }
            T::RemoveSensor => {
                self.remove_sensor();
                cx.request_redraw_all();
            }
            T::NoTach(index) => {
                if let Some(channel) = self.edit.channels.iter_mut().find(|channel| channel.index == index) {
                    channel.tach = !channel.tach;
                    self.after_edit();
                    cx.request_redraw_all();
                }
            }
            T::Identify(channel) => {
                if let Some(command) = engine::identify(channel, self.headers().len()) {
                    self.send(command, cx.now());
                    cx.request_redraw_all();
                }
            }
            T::GroupColor(id) => {
                if let Some(color) = self.edit.fan_group(id).and_then(|g| g.color.as_deref()) {
                    self.group_color = Some(color_edit::ColorEdit::new(id, color));
                    cx.request_redraw_all();
                }
            }
            T::StartStop => {
                self.commit_numbers(|t| t.page() == Some(Page::Fans));
                // Done on the Measure view goes back to Start / Stop.
                if self.measure.open {
                    self.measure.open = false;
                } else {
                    self.start_stop = !self.start_stop;
                }
                if self.start_stop {
                    self.load_measured();
                }
                cx.request_redraw_all();
            }
            T::Measure | T::MeasureAll | T::MeasureFan(_) | T::UseMeasured => {
                self.commit_numbers(|t| t.page() == Some(Page::Fans));
                self.measure_action(t, cx.now());
                cx.request_redraw_all();
            }
            T::OrganizeFans => {
                self.fan_motion = None;
                self.commit_numbers(|_| true);
                self.organizing = !self.organizing;
                self.sync_channels();
                cx.request_redraw_all();
            }
            T::FindFans | T::SetupPrimary | T::SetupNo | T::SetupCancel | T::SetupTach | T::SetupCaseFan => {
                self.setup_action(t, cx.now());
                cx.request_redraw_all();
            }
            T::Tune(_) | T::TuneFans(_) | T::ConfigNew | T::ConfigRename | T::ConfigDelete | T::ConfigSwitch
            | T::ConfigConfirm | T::ConfigDiscard | T::ConfigCancel => {
                self.configuration_action(t);
                cx.request_redraw_all();
            }
            T::Apply => {
                self.commit_numbers(|_| true);
                if self.pending.is_empty() || !self.ask_to_leave(question::Leave::Apply) {
                    self.do_apply();
                }
                cx.request_redraw_all();
            }
            T::Revert => {
                self.do_revert();
                cx.request_redraw_all();
            }
            t if t.page() == Some(Page::Settings) => self.activate_setting(cx, t),
            _ => {}
        }
    }

    // ---- the 1 s tick -------------------------------------------------------------------------

    fn arm_tick(&mut self, cx: &mut Cx<'_, Message>) {
        cx.timer_at("tick", cx.now() + Duration::from_secs(1));
    }

    fn poll_history(&mut self) -> bool {
        let pid = self.status.as_ref().filter(|_| self.view.reading()).map(|block| block.pid);
        let old_names = self.history.data.names().cloned();
        let changed = self.source.poll_history(pid, &mut self.history.data);
        if changed {
            self.history.invalidate();
            if old_names.as_ref() != self.history.data.names() {
                self.history.cancel_press();
            }
        }
        changed
    }

    /// Polls the status, updates the histories and the last-good watches, and asks for the
    /// redraw of only what changed on the page shown.
    fn on_tick(&mut self, cx: &mut Cx<'_, Message>, layout: Option<&Layout>) {
        let now = cx.now();
        let now_ms = logic::unix_now_ms();
        let old_status = self.status;
        let identify_busy = self.identify_busy();
        let old_overview = self.overview.clone();
        let old_input = self.live_input();
        let old_duty = self.live_duty();
        let old_reading = (self.view.alive(), self.view.reading());
        let history_menu_open = self.history.menu.is_some();

        let old_headers = self.headers();
        self.status = self.source.poll();
        let configuration_changed = self.poll_configurations();
        let headers = self.headers();
        let headers_changed = headers.len() != old_headers.len() || !std::ptr::eq(headers.as_ptr(), old_headers.as_ptr());
        if headers_changed {
            let board = self.description();
            self.saved.channels = logic::expand_channels(std::mem::take(&mut self.saved.channels), board);
            self.edit.channels = logic::expand_channels(std::mem::take(&mut self.edit.channels), board);
            self.fan_scroll = 0;
            self.overview_scroll = 0;
            self.sync_channels();
            self.sync_sensor_editor();
        }
        let continuous = self.last_poll.is_some_and(|t| now_ms.saturating_sub(t) <= 5000)
            && old_reading.0;
        let previous = self.history.data.position();
        if self.page == Page::Sensors { self.history.capture_edge(); }
        self.record_samples(now, now_ms);
        self.rebuild_overview();
        if self.tick_tuning() {
            cx.request_redraw_all();
        }
        if headers_changed {
            self.stop_measuring();
            self.load_measured();
        }
        if self.tick_measure(now) {
            cx.request_redraw_all();
        }
        if self.tick_tune_fans(now) {
            cx.request_redraw_all();
        }
        if (self.take_suite_end() | self.take_tune_fans_end()) && !cx.focused() {
            icon::flash();
        }
        let continuous = continuous && self.view.alive();
        let history_changed = self.page == Page::Sensors && self.poll_history();
        let advanced = previous.is_some_and(|(generation, second)| {
            self.history.data.position() == Some((generation, second.wrapping_add(1)))
        });
        self.history.sample(now, continuous, history_changed && advanced && continuous);

        if configuration_changed || self.configurations_open() {
            if configuration_changed || old_overview.banner != self.overview.banner {
                cx.request_redraw_all();
            }
            return;
        }

        if self.wizard.is_some() {
            if headers_changed {
                self.wizard = None;
            } else {
                self.update_setup(now);
            }
            cx.request_redraw_all();
            return;
        }

        if headers_changed {
            cx.request_redraw_all();
            return;
        }
        let Some(layout) = layout else {
            cx.request_redraw_all();
            return;
        };
        if old_status.as_ref().map(|s| s.config_revision) != self.status.as_ref().map(|s| s.config_revision) {
            cx.request_redraw(layout.footer_text);
        }
        // A state that changed the banner's presence or height moves the whole Overview.
        if self.page == Page::Overview {
            let banner_moved = old_overview.banner.as_ref().map(|b| (&b.title, &b.message, &b.action))
                != self.overview.banner.as_ref().map(|b| (&b.title, &b.message, &b.action))
                || old_overview.rows.iter().any(|row| !row.clickable) != self.show_setup_banner()
                || old_overview.tiles.len() != self.overview.tiles.len();
            if banner_moved {
                cx.request_redraw(layout.content);
                return;
            }
            if old_overview.badge != self.overview.badge
                || old_overview.poll != self.overview.poll
                || old_overview.pause != self.overview.pause
                || old_overview.pausing != self.overview.pausing
            {
                cx.request_redraw(layout.head);
            }
            for (i, (a, b)) in old_overview.tiles.iter().zip(&self.overview.tiles).enumerate() {
                if (a != b || continuous)
                    && let Some(&r) = layout.tiles.get(i)
                {
                    cx.request_redraw(r);
                }
            }
            if old_overview.summary != self.overview.summary || old_overview.pending != self.overview.pending {
                cx.request_redraw(layout.fan_head);
            }
            for (i, (a, b)) in old_overview.rows.iter().zip(&self.overview.rows).enumerate() {
                if a != b
                    && layout.overview_visible.clone().any(|pos|layout.order[pos]==i)
                    && let Some(&r) = layout.fan_rows.get(i)
                {
                    cx.request_redraw(r);
                }
            }
            return;
        }
        // Only the live parts of the other pages: the curve's marker and "now" line, the
        // sensor's live reading and sparkline, the fan's speed and Identify countdown.
        match self.page {
            Page::Curves => {
                let (new_input, new_duty) = (self.live_input(), self.live_duty());
                if old_input.0 != new_input.0
                    || old_input.1.to_bits() != new_input.1.to_bits()
                    || old_duty.to_bits() != new_duty.to_bits()
                {
                    cx.request_redraw(layout.plot.inset(-8.0));
                    cx.request_redraw(layout.input_now);
                }
            }
            Page::Sensors => {
                if history_changed || old_reading != (self.view.alive(), self.view.reading()) {
                    if history_menu_open && self.history.menu.is_none() {
                        cx.request_redraw_all();
                    } else {
                        cx.request_redraw(layout.history_card);
                    }
                }
                if continuous || sensors_changed(old_status.as_ref(), self.status.as_ref()) {
                    cx.request_redraw(layout.list_rows);
                    cx.request_redraw(layout.se_head);
                }
            }
            Page::Fans => {
                let identify_changed = identify_busy != self.identify_busy();
                for i in layout.f_visible.clone().map(|pos|layout.order[pos]) {
                    let changed = channel_changed(old_status.as_ref(), self.status.as_ref(), i);
                    if changed {
                        cx.request_redraw(layout.c_reading[i]);
                    }
                    if (changed || identify_changed || self.identify_sent[i].is_some())
                        && let Some(button) = layout.c_identify[i]
                    {
                        cx.request_redraw(button.inset(-2.0));
                    }
                }
            }
            Page::Overview | Page::Settings => {}
        }
        // The quiet footer line names the engine's state.
        if self.pending.is_empty() && old_overview.badge != self.overview.badge {
            cx.request_redraw(layout.footer_text);
        }
    }

    /// Feeds one poll's readings into the sparklines and the last-good watches, and clears
    /// pending commands once the engine answers (or after [`WAIT`]).
    fn record_samples(&mut self, now: Instant, now_ms: u64) {
        let view = logic::engine_view(self.status.as_ref(), now_ms, self.saved.poll_interval_ms);
        if view.alive() {
            self.starting = false;
            self.start_error = None;
        }
        if !view.can_pause() || self.pause_sent.is_some_and(|at| now.duration_since(at) >= WAIT) {
            self.pause_sent = None;
        }
        if !view.can_resume() || self.resume_sent.is_some_and(|at| now.duration_since(at) >= WAIT) {
            self.resume_sent = None;
        }
        if let Some(block) = self.status.as_ref().filter(|_| view.alive()) {
            // A gap longer than a few ticks (the window was minimized) puts one break in each
            // sparkline so the line does not bridge across minutes it did not see.
            let gap = self.last_poll.is_some_and(|last| now_ms.saturating_sub(last) > 5000);
            self.last_poll = Some(now_ms);
            for b in logic::BuiltIn::BOTH {
                let value = b.value(block);
                self.watch[b.at()].observe(value, now_ms);
                let slot = self.hist.slot(b.source());
                if gap {
                    self.hist.push(slot, f32::NAN);
                }
                self.hist.push(slot, value);
            }
            for (name, value) in block.sensors() {
                let slot = self.hist.slot(name);
                if gap {
                    self.hist.push(slot, f32::NAN);
                }
                self.hist.push(slot, value);
            }
            for i in 0..CHANNEL_COUNT {
                if block.channels[i].identify_seconds() > 0
                    || self.identify_sent[i].is_some_and(|at| now.duration_since(at) >= WAIT)
                {
                    self.identify_sent[i] = None;
                }
            }
        } else {
            self.identify_sent = [None; CHANNEL_COUNT];
        }
        self.read_hand_back(&view, now);
    }

    /// Reads the hand-back record while the engine is off: at once when it goes off, then
    /// every [`HAND_BACK_EVERY`]. Forgotten while an engine publishes, so the next stop reads
    /// it afresh.
    fn read_hand_back(&mut self, view: &EngineView, now: Instant) {
        if *view != EngineView::Off {
            self.hand_back = None;
        } else if self.hand_back.as_ref().is_none_or(|(_, at)| now.duration_since(*at) >= HAND_BACK_EVERY) {
            self.hand_back = Some((self.source.hand_back(), now));
        }
    }

    // ---- the frame ----------------------------------------------------------------------------

    /// Paints a whole frame (clipped by the painter to the frame's damage) from the models. No
    /// `Cx`: the screenshot test calls this on a bare painter; [`App::draw`] wraps it with the
    /// caret blink and the snap-layouts button.
    pub fn draw_all(
        &mut self,
        p: &mut Painter,
        size: (f32, f32),
        caret_on: bool,
        window_focused: bool,
        mut frost: impl FnMut(&mut Painter, Rect),
    ) {
        let (w, h) = size;
        let layout = Layout::compute(p, self, w, h);
        self.declare_focus(&layout);

        ui::frame(p, &self.pal, &self.rail, w, h, self.logo.as_mut(), self.high_contrast);
        if !chrome::NATIVE_FRAME {
            for (r, cap) in ui::caption_rects(w).into_iter().zip([Cap::Close, Cap::Max, Cap::Min]) {
                let hovered = self.hover == Some(T::Caption(cap));
                chrome::draw_win_button(
                    p,
                    &self.pal,
                    cap.into(),
                    r,
                    self.maximized,
                    hovered,
                    self.pressed.shows_pressed(&T::Caption(cap), self.hover.as_ref()),
                );
            }
        }
        // Backdrops cover the chrome beneath the page and its popups.
        frost(p, Rect::new(0.0, 0.0, w, logic::TITLE));
        frost(p, Rect::new(0.0, logic::TITLE, logic::RAIL, h - logic::TITLE));
        if self.configurations_open() {
            configurations::draw(self, p, &layout, caret_on, window_focused);
        } else {
            match self.page {
                Page::Overview => overview::draw(self, p, &layout, window_focused),
                Page::Curves => curves::draw(self, p, &layout, caret_on, window_focused),
                Page::Sensors => sensors::draw(self, p, &layout, caret_on, window_focused),
                Page::Fans if self.wizard.is_some() => setup::draw(self, p, &layout, caret_on, window_focused),
                Page::Fans => fans::draw(self, p, &layout, caret_on, window_focused),
                Page::Settings => settings::draw(self, p, &layout, window_focused, caret_on),
            }
            if self.page.edits() && self.wizard.is_none() {
                self.draw_footer(p, &layout, window_focused);
            }
        }
        // Open drop-down lists and field edit menus, over everything, last (rules 3 and 5).
        let page = Rect::new(0.0, 0.0, w, h);
        for t in DROPDOWNS {
            if self.widget_on_page(t)
                && let Some(slot) = t.dd_slot()
            {
                dropdown::draw_dropdown_menu(p, &self.pal, &mut self.dds[slot], page);
            }
        }
        for num in &mut self.nums {
            num.input.draw_menu(p, &self.pal, page);
        }
        for text in &mut self.texts {
            text.input.draw_menu(p, &self.pal, page);
        }
        if let Some(color) = &mut self.tray_picker.color {
            color.draw(p, &self.pal, layout.tray_settings, page, self.high_contrast);
        }
        if let Some(menu) = &mut self.tray_picker.menu {
            menu.set_high_contrast(self.high_contrast);
            menu.draw_in(p, &self.pal, page);
        }
        if let Some(menu) = &mut self.history.menu {
            menu.set_high_contrast(self.high_contrast);
            menu.draw_in(p, &self.pal, page);
        }
        if let Some(picker) = &mut self.group_color {
            picker.draw(p, &self.pal, layout.swatch[picker.source as usize], page, self.high_contrast);
        }
        if let Some(mut dialog) = self.import_dialog.take() {
            dialog.draw(p, self, page, window_focused);
            self.import_dialog = Some(dialog);
        }
        if let Some(mut question) = self.question.take() {
            question.draw(p, self, page, window_focused);
            self.question = Some(question);
        }
        self.focus.end_frame();
        self.layout = Some(layout);
    }

    /// Declares this frame's Tab stops in visual order.
    fn declare_focus(&mut self, layout: &Layout) {
        self.focus.begin_frame();
        self.focus.add(T::Rail);
        let mut stops: Vec<T> = Vec::new();
        if self.configurations_open() {
            for t in layout.configurations.targets() {
                // A held − or + that reaches its end keeps the keyboard.
                if self.enabled(t, layout) || (self.hold_repeats(t) && self.focus.is_focused(t)) {
                    self.focus.add(t);
                }
            }
            return;
        }
        if self.page == Page::Fans && self.wizard.is_some() {
            for t in [T::SetupName, T::SetupProfile, T::SetupTach, T::SetupCaseFan, T::SetupCancel, T::SetupNo, T::SetupPrimary] {
                if self.enabled(t, layout) {
                    self.focus.add(t);
                }
            }
            return;
        }
        stops.extend([T::UseMeasured, T::Measure, T::MeasureAll, T::StartStop,T::OrganizeFans,T::FindFans]);
        match self.page {
            Page::Overview => {
                stops.push(T::Pause);
                stops.push(T::BannerAction);
                for i in layout.overview_visible.clone().map(|pos|layout.order[pos]) {
                    stops.push(T::FanRow(i));
                }
            }
            Page::Curves => {
                for i in 0..layout.segs.len() {
                    stops.push(T::Profile(i));
                }
                stops.extend([T::AddCurve, T::DuplicateCurve, T::DeleteCurve, T::CurveName]);
                stops.extend([T::ProfilePicker, T::PointTemp, T::PointDuty, T::RemovePoint, T::Graph, T::InputDd]);
                stops.extend([T::CurveFirst, T::CurveSecond, T::CurveOperation, T::CurveExtra]);
                stops.extend((0..7).map(T::CurveValue));
                stops.extend(RESPONSE);
                stops.push(T::NvidiaFans);
                stops.push(T::LimitCheck);
                stops.push(T::ResponseKind);
            }
            Page::Sensors => {
                stops.extend([T::HistorySeries, T::HistoryMetric, T::HistoryRange, T::HistoryLegend]);
                for i in 0..self.edit.sensors.len() {
                    stops.push(T::SensorRow(i));
                }
                stops.extend([
                    T::TraySettings,
                    T::AddSensor,
                    T::RemoveSensor,
                    T::SensorName,
                    T::SensorKind,
                    T::SensorSource,
                    T::MixFn,
                    T::SensorWindow,
                ]);
                for i in 0..layout.s_chips.len() {
                    stops.push(T::ChipSource(i));
                }
                stops.push(T::AddSource);
            }
            Page::Fans => {
                for i in layout.f_visible.clone().map(|pos|layout.order[pos]) {
                    let index = i as u8;
                    if self.start_stop {
                        stops.extend([T::StartDuty(index), T::StartDuration(index), T::StopDuty(index), T::MeasureFan(index)]);
                        continue;
                    }
                    stops.extend([T::MoveFan(index),T::FanGroup(index),T::GroupColor(index),T::ChanName(index), T::ChanProfile(index), T::ChanMin(index), T::Identify(index), T::NoTach(index)]);
                }
            }
            Page::Settings => stops.extend(settings::TARGETS),
        }
        if self.page.edits() {
            stops.extend([T::Revert, T::Apply]);
        }
        for t in stops {
            if self.enabled(t, layout) {
                self.focus.add(t);
            }
        }
    }

    /// The footer common to every editing page: Apply and Revert only while something is
    /// pending, with what is pending; otherwise one quiet line. Validation or save errors take
    /// the line in the danger ink.
    fn draw_footer(&self, p: &mut Painter, layout: &Layout, window_focused: bool) {
        let pal = &self.pal;
        let cy = layout.footer_top + logic::FOOTER / 2.0;
        ui::divider(p, pal, layout.left, layout.footer_top, layout.width);
        let error = self.deletion_block.as_ref().or(self.errors.first()).or(self.load_error.as_ref()).or(self.engine_error.as_ref());
        if let Some(error) = error {
            let more = if self.deletion_block.is_none() && self.errors.len() > 1 { format!(" (+{} more)", self.errors.len() - 1) } else { String::new() };
            let text = format!("{}{more}", error.trim());
            p.icon(glyph::WARN, 13.0, layout.left + 6.0, cy, pal.danger);
            p.text(Face::Semibold, 12.0, layout.left + 20.0, cy, &text, pal.danger, layout.footer_text.w);
        } else if let Some(pending) = self.pending.footer(self.page) {
            ui::dot(p, pal, layout.left + 5.0, cy, 3.5, pal.accent);
            p.text(Face::Semibold, 12.5, layout.left + 18.0, cy, &pending, pal.text, layout.footer_text.w);
        } else {
            p.icon(glyph::CHECK, 13.0, layout.left + 6.0, cy, ui::ok_ink(pal));
            let line = logic::footer_quiet(&self.view, self.fresh, self.saved_accepted());
            p.text(Face::Ui, 12.0, layout.left + 20.0, cy, line, pal.muted, layout.footer_text.w);
        }
        if !self.pending.is_empty() {
            for (t, label, kind, r) in [
                (T::Revert, "Revert", Kind::Secondary, layout.revert),
                (T::Apply, "Apply", Kind::Primary, layout.apply),
            ] {
                button::draw(p, pal, r, label, kind, self.button_look(t, layout, window_focused));
            }
        }
    }

    /// The resting/hover/pressed/focused look of a plain button `t`, checked against this
    /// frame's `layout`.
    pub(super) fn button_look(&self, t: T, layout: &Layout, window_focused: bool) -> ButtonLook {
        ButtonLook {
            hovered: self.hover == Some(t),
            pressed: self.pressed.shows_pressed(&t, self.hover.as_ref()),
            focused: self.focus.ring_visible(t) && window_focused,
            disabled: !self.enabled(t, layout),
            high_contrast: self.high_contrast,
            ..ButtonLook::default()
        }
    }

    /// The resting/hover/pressed/focused look of a check box `t`, checked against this frame's
    /// `layout` (its `rect` is the one to test the pointer against).
    pub(super) fn checkbox_look(&self, t: T, layout: &Layout, window_focused: bool) -> ChoiceLook {
        let r = layout.rect_of(t).unwrap_or_default();
        ChoiceLook {
            hovered: self.pointer.is_some_and(|(x, y)| r.contains(x, y)),
            pressed: self.pressed.shows_pressed(&t, self.hover.as_ref()),
            focused: self.focus.ring_visible(t) && window_focused,
            disabled: !self.enabled(t, layout),
            high_contrast: self.high_contrast,
        }
    }

    /// The resting/hover/focused look of a drop-down `t`.
    pub(super) fn dropdown_look(&self, t: T, r: Rect, window_focused: bool, disabled: bool) -> DropdownLook {
        DropdownLook {
            hovered: self.pointer.is_some_and(|(x, y)| r.contains(x, y)),
            focused: self.focus.ring_visible(t) && window_focused,
            disabled,
        }
    }

    /// Draws one number field `t` into `r`.
    pub(super) fn draw_number(
        &mut self,
        p: &mut Painter,
        t: T,
        r: Rect,
        caret_on: bool,
        window_focused: bool,
        disabled: bool,
    ) {
        let Some(slot) = t.num_slot() else { return };
        let focused = self.focus.is_focused(t) && window_focused;
        let look = number::Look {
            focused,
            disabled,
            hovered: self.hover_num.filter(|(which, _)| *which == t).map_or(number::Hit::Outside, |(_, hit)| hit),
            high_contrast: self.high_contrast,
        };
        number::draw(p, &self.pal, r, &mut self.nums[slot].nf, look, caret_on && focused);
    }

    /// Draws one framed text field `t` into `r`.
    pub(super) fn draw_text(
        &mut self,
        p: &mut Painter,
        t: T,
        r: Rect,
        caret_on: bool,
        window_focused: bool,
        disabled: bool,
    ) {
        let Some(slot) = t.text_slot() else { return };
        let focused = self.focus.is_focused(t) && window_focused;
        let clear = self.texts[slot].field.clear_rect(r);
        let hovered_clear = self.pointer.is_some_and(|(x, y)| clear.is_some_and(|c| c.contains(x, y)));
        let pressed_clear = self.texts[slot].field.clear_held();
        let look = field::Look {
            focused,
            disabled,
            hovered_clear,
            pressed_clear,
            high_contrast: self.high_contrast,
        };
        field::draw(p, &self.pal, r, &mut self.texts[slot].field, look, caret_on && focused);
    }

    /// Every field input's timer, each under its own name: only fires while a field is edited.
    fn field_timers(&mut self, cx: &mut Cx<'_, Message>, name: &str, layout: Option<&Layout>) {
        let Some(layout) = layout else { return };
        let scale = cx.scale();
        for t in TEXTS {
            let Some(slot) = t.text_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            let text = &mut self.texts[slot];
            let area = text.field.input_area(r, scale);
            text.input.on_timer(cx, text.field.field_mut(), area, name);
        }
        for t in NUMBERS {
            let Some(slot) = t.num_slot() else { continue };
            let r = layout.rect_of(t).unwrap_or_default();
            let num = &mut self.nums[slot];
            let area = num.nf.input_area(r, scale);
            num.input.on_timer(cx, num.nf.field_mut(), area, name);
        }
    }

    fn save_place(&mut self, place: String) {
        self.save_window_settings(|prefs| prefs.place = Some(place));
    }

    /// Whether a close has to wait for an answer: never while Windows ends the session or Setup
    /// closes the window for an update.
    fn ask_before_close(&mut self, session_ending: bool) -> bool {
        !session_ending && self.ask_to_leave(question::Leave::Close)
    }

    /// The window was asked to close: a running suite or Tune fans asks first.
    fn request_close(&mut self, cx: &mut Cx<'_, Message>) {
        if self.ask_before_close(icon::session_ending()) {
            if cx.window().is_minimized() == Some(true) {
                cx.restore(); // closed from the taskbar: the question must be seen
            }
            cx.request_redraw_all();
        } else {
            self.close_window(cx);
        }
    }

    fn close_window(&mut self, cx: &mut Cx<'_, Message>) {
        self.stop_measuring();
        self.stop_tune_fans();
        self.save_tuning();
        if let Some(value) = self.saver.capture_now(cx.window()) {
            self.save_place(value);
        }
        cx.exit();
    }

    fn place_changed(&mut self, cx: &mut Cx<'_, Message>) -> Option<Instant> {
        self.settings.path.is_some().then(|| self.saver.changed(cx.now()))
    }
}

impl App for FanApp {
    type Message = Message;

    fn damage_regions(&self) -> bool {
        true
    }

    fn start(&mut self, cx: &mut Cx<'_, Message>) {
        self.high_contrast = cx.high_contrast();
        if self.high_contrast {
            self.pal = ui::palette(self.pal.dark, true);
        }
        self.apply_backdrop(cx);
        if let Some(saved) = &self.settings.prefs.place {
            cx.restore_place(saved);
        }
        if self.check_updates_at_start(cx) && self.show_update {
            self.show_update(cx);
        }
        // The first status now, so the first visible frame has values in it.
        let layout = self.layout.take();
        self.on_tick(cx, layout.as_ref());
        self.layout = layout;
        // With that first look at the status, start a stopped engine as the banner's button
        // would. The probe for elevated update work runs only for a launch that may start it.
        let busy = self.auto_start && update::elevated_work_running();
        if self.auto_start_due(busy) {
            self.start_engine(cx.proxy());
            cx.request_redraw_all();
        }
        self.arm_tick(cx);
        // The toolkit sets no window icon on Windows: ours comes from the embedded resource,
        // once the window is up (the tick tries again if it was not shown yet).
        icon::apply();
        if let Some(seconds) = self.seconds {
            cx.timer_at("close", cx.now() + Duration::from_secs(seconds));
        }
    }

    fn message(&mut self, cx: &mut Cx<'_, Message>, message: Message) {
        match message {
            Message::Started(result) => {
                self.starting = false;
                self.start_error = result.err();
                self.rebuild_overview();
                cx.request_redraw_all();
            }
            Message::SignIn(actual, failed) => {
                self.signin_finished(actual, failed);
                cx.request_redraw_all();
            }
            Message::Update(event) => self.update_finished(cx, event),
            Message::PawnIo(event) => self.pawnio_finished(cx, event),
            Message::ImportReady(result) => {
                self.answer_leave(false); // one dialog at a time; the suite keeps running
                self.show_import(result);
                self.update_ime(cx);
                cx.request_redraw_all();
            }
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, Message>, e: Event) {
        let mut layout = self.layout.take();
        self.handle_event(cx, e, &mut layout);
        self.layout = layout;
        self.mark_pending_configuration();
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Message>, name: &str) {
        let layout = self.layout.take();
        match name {
            "tick" => {
                let minimized = cx.window().is_minimized() == Some(true);
                let (w, h) = cx.size();
                if (cx.hidden() || minimized || w <= 0.0 || h <= 0.0)
                    && !self.tuning_recording() && !self.tuning_fans() && !self.measuring()
                {
                    // These still need status samples, and their holds renewals, out of sight.
                } else {
                    icon::apply(); // the one icon the window gets, if `start` was too early
                    self.on_tick(cx, layout.as_ref());
                    self.mark_pending_configuration();
                    // Asked for from the tray. It waits for Find my fans and a tuning suite to end.
                    if self.wizard.is_none() && !self.tuning_recording() && icon::take_show_update() {
                        self.show_update(cx);
                    }
                    self.arm_tick(cx);
                }
            }
            "charts" => {
                if let Some(l) = &layout
                    && !cx.hidden() && cx.window().is_minimized() != Some(true)
                    && !self.configurations_open()
                {
                    match self.page {
                        Page::Sensors => {
                            cx.request_redraw(l.history_card);
                            cx.request_redraw(l.se_head);
                        }
                        Page::Overview => {
                            for &r in &l.tiles { cx.request_redraw(r); }
                        }
                        _ => {}
                    }
                }
            }
            "fan-motion" => self.animate_fan(cx),
            "close" => {
                self.stop_tune_fans();
                self.save_tuning();
                cx.exit();
            }
            configurations::HOLD_TIMER => {
                if self.hold_tick() {
                    cx.timer_at(configurations::HOLD_TIMER, cx.now() + configurations::EVERY);
                }
                cx.request_redraw_all();
            }
            configurations::SAVE_TIMER => {
                self.save_tuning();
                cx.request_redraw_all();
            }
            settings::CHECK_TIMER => {
                self.automatic_check(cx);
                cx.timer_at(settings::CHECK_TIMER, cx.now() + settings::CHECK_POLL);
                cx.request_redraw_all();
            }
            "place" => {
                if let Some(value) = self.saver.capture(cx.now(), cx.window()) {
                    self.save_place(value);
                }
            }
            _ => self.field_timers(cx, name, layout.as_ref()),
        }
        self.layout = layout;
    }

    fn draw(&mut self, cx: &mut Cx<'_, Message>, p: &mut Painter, _damage: Rect) {
        if self.page == Page::Settings && self.settings.signin_refresh && !self.settings.demo {
            self.query_signin(cx, None);
        }
        let (w, h) = cx.size();
        self.maximized = cx.maximized();
        let mut caret_on = false;
        let field = self.focus.focused().filter(|t| t.is_number() || t.is_text());
        if let Some(t) = field
            && cx.focused()
        {
            match self.blink {
                Some(period) => {
                    caret_on = cx.anim().blink("caret", period, period);
                    if let Some(area) = self.text_surface_rect(t) {
                        cx.animating(area);
                    }
                }
                None => caret_on = true,
            }
        }
        let live = matches!(self.page, Page::Overview | Page::Sensors) && !self.configurations_open();
        let reduced = !live || !cx.anim().animates();
        // Size the frame cadence to the largest moving sample interval on the page.
        let spacing = self.layout.as_ref().map_or(0., |l| {
            let step = if self.page == Page::Sensors {
                (l.history_plot.w / (self.history.minutes * 60 - 1) as f32)
                    .max(190. / (logic::HISTORY - 1) as f32)
            } else {
                l.tiles.iter().map(|r| r.w).fold(0., f32::max) / (logic::HISTORY - 1) as f32
            };
            // Subpixel steps keep even narrow traces moving between polls.
            f64::from(step * p.scale) * 4.
        });
        if let Some(next) = self.history.frame(cx.now(), reduced, spacing) {
            cx.timer_at("charts", next);
        }
        self.draw_all(p, (w, h), caret_on, cx.focused(), |p, r| cx.frost(p, r));
        if self.organizing && matches!(self.focus.focused(), Some(T::ChanName(_))) {
            self.update_ime(cx);
        }
        // Windows 11's snap layouts over the maximize button, clear of the resize band.
        if !chrome::NATIVE_FRAME {
            let mut max = ui::caption_rects(w)[1];
            if !cx.maximized() {
                max.y += window::EDGE;
                max.h -= window::EDGE;
            }
            cx.set_maximize_button(Some(max));
        }
    }
}

impl FanApp {
    fn handle_event(&mut self, cx: &mut Cx<'_, Message>, e: Event, layout: &mut Option<Layout>) {
        if self.question_event(cx, &e) || self.import_event(cx, &e) {
            return;
        }
        if self.fan_drag.is_some() && self.drag_event(cx, layout.as_ref(), &e) {
            return;
        }
        if press::is_lost(&e) {
            self.let_go();
        }
        let widget_event = matches!(
            &e,
            Event::PointerMove { .. }
                | Event::Press { .. }
                | Event::Release { .. }
                | Event::Key(_)
                | Event::Wheel { .. }
                | Event::Text(_)
                | Event::Preedit(_)
                | Event::MenuKey { .. }
                | Event::PressLost { .. }
                | Event::Focus(false)
                | Event::Scale(_)
        );
        if widget_event
            && let Some(l) = layout.as_ref()
            && self.route_widgets(cx, l, &e)
        {
            return;
        }
        match e {
            Event::PointerMove { x, y } => {
                self.pointer = Some((x, y));
                let Some(layout) = layout.as_ref() else { return };
                if self.page == Page::Sensors {
                    let hovering = !self.tray_picker.is_open() && self.history.menu.is_none()
                        && !self.dds.iter().any(Dropdown::is_open)
                        && layout.history_plot.contains(x, y)
                        && !self.history.data.is_empty();
                    let hover = hovering.then_some(x);
                    if self.history.hover != hover {
                        self.history.hover = hover;
                        cx.request_redraw(layout.history_card);
                    }
                }
                if self.page == Page::Curves && self.graph_event(cx, layout, &e) {
                    return;
                }
                let look = ui::rail_look(&self.pal, self.high_contrast);
                if self.rail.hover(layout.rail, &look, x, y) {
                    cx.request_redraw(layout.rail);
                }
                let target = self.plain_target(layout, x, y);
                if target != self.hover {
                    if let Some(old) = self.hover {
                        self.redraw_hover(cx, layout, old);
                    }
                    self.hover = target;
                    if let Some(t) = target {
                        self.redraw_hover(cx, layout, t);
                    }
                    self.hold_moved();
                }
                let hit = self.hover_number(layout, x, y);
                if hit != self.hover_num {
                    if let Some((old, _)) = self.hover_num
                        && let Some(r) = layout.rect_of(old)
                    {
                        cx.request_redraw(r.inset(-4.0));
                    }
                    self.hover_num = hit;
                    if let Some((t, _)) = hit
                        && let Some(r) = layout.rect_of(t)
                    {
                        cx.request_redraw(r.inset(-4.0));
                    }
                }
                let cursor = self.want_cursor(layout, x, y);
                if cursor != self.last_cursor {
                    cx.set_cursor(cursor);
                    self.last_cursor = cursor;
                }
            }
            Event::PointerLeave => {
                self.pointer = None;
                self.hover = None;
                self.hold_moved();
                self.hover_num = None;
                self.hover_point = None;
                self.history.hover = None;
                self.rail.leave();
                if self.last_cursor != mdshared_ui::cursor::Cursor::Default {
                    cx.set_cursor(mdshared_ui::cursor::Cursor::Default);
                    self.last_cursor = mdshared_ui::cursor::Cursor::Default;
                }
                cx.request_redraw_all();
            }
            Event::Press { x, y, button, clicks } => {
                let Some(layout) = layout.as_ref() else { return };
                if self.page == Page::Curves && self.graph_event(cx, layout, &e) {
                    return;
                }
                if button == MouseButton::Left
                    && self.rail.press(layout.rail, &ui::rail_look(&self.pal, self.high_contrast), x, y)
                {
                    cx.request_redraw(layout.rail);
                    return;
                }
                let target = self.plain_target(layout, x, y);
                if let Some(t) = target
                    && button == MouseButton::Left
                {
                    if let T::MoveFan(id) = t {
                        self.set_focus(cx, Some(t));
                        self.lift_fan(cx,id,x,y);
                        self.pointer = Some((x,y));
                        cx.request_redraw_all();
                        return;
                    }
                    self.pressed.press(t);
                    if self.hold_press(t) {
                        cx.timer_at(configurations::HOLD_TIMER, cx.now() + configurations::DELAY);
                    }
                    self.redraw_hover(cx, layout, t);
                    if !matches!(t, T::Caption(_)) {
                        self.set_focus(cx, Some(t));
                        self.focus.pointer_used();
                    }
                    return;
                }
                // The bare title row: drag, or double click for maximize/restore.
                if target.is_none() && y < logic::TITLE {
                    if clicks == 2 && button == MouseButton::Left {
                        cx.title_double_click();
                    } else if button == MouseButton::Left {
                        cx.drag_window();
                    }
                }
            }
            Event::Release { x, y, button } => {
                let Some(layout) = layout.as_ref() else { return };
                if self.page == Page::Curves && self.graph_event(cx, layout, &e) {
                    return;
                }
                if button == MouseButton::Left && self.hold_end() {
                    self.pressed.cancel();
                    cx.request_redraw_all();
                    return;
                }
                if button == MouseButton::Left {
                    match self.rail.release(layout.rail, &ui::rail_look(&self.pal, self.high_contrast), x, y) {
                        rail::Outcome::Chose(id) => {
                            self.choose_rail(id);
                            cx.request_redraw_all();
                            return;
                        }
                        rail::Outcome::Ignored => {}
                        _ => cx.request_redraw(layout.rail),
                    }
                }
                let target = self.plain_target(layout, x, y);
                if let Some(t) = target {
                    self.redraw_hover(cx, layout, t);
                }
                if let Some(t) = self.pressed.release(target.as_ref())
                    && button == MouseButton::Left
                {
                    self.activate(cx, t);
                }
            }
            Event::Wheel { dy, .. } => {
                if let Some(layout) = layout.as_ref()
                    && self.pointer.is_some_and(|(x, y)| match self.page {
                        Page::Fans => layout.f_card.contains(x, y),
                        Page::Overview => layout.fan_card.contains(x, y),
                        _ => false,
                    })
                {
                    let delta = if dy < 0.0 { 1 } else if dy > 0.0 { -1 } else { 0 };
                    if self.scroll_headers(layout, delta) {
                        cx.request_redraw_all();
                    }
                }
                if let Some(layout) = layout.as_ref()
                    && self.pointer.is_some_and(|(x, y)| layout.configurations.scroll_view.contains(x, y))
                    && self.scroll_tune_fans(layout, -dy) == Some(true)
                {
                    cx.request_redraw_all();
                }
                if let Some(layout) = layout.as_ref()
                    && self.wheel_settings(layout, dy)
                {
                    cx.request_redraw_all();
                }
                // Scrolling the sensor list when the pointer is over it.
                if self.page == Page::Sensors
                    && let Some(layout) = layout.as_ref()
                    && self.pointer.is_some_and(|(x, y)| layout.list_rows.contains(x, y))
                {
                    let rows = mdshared_ui::rows::Rows::new(
                        layout::SENSOR_ROW_H,
                        layout.list_view,
                        self.edit.sensors.len(),
                    );
                    let next = rows.clamp_scroll(self.list_scroll - dy);
                    if (next - self.list_scroll).abs() > 0.5 {
                        self.list_scroll = next;
                        cx.request_redraw(layout.list);
                    }
                }
                if self.page == Page::Sensors
                    && let Some(layout) = layout.as_ref()
                    && self.pointer.is_some_and(|(x, y)| layout.editor.contains(x, y))
                    && layout.s_scroll_max > 0.0
                {
                    let next = (self.sensor_scroll.min(layout.s_scroll_max) - dy).clamp(0.0, layout.s_scroll_max);
                    if (next - self.sensor_scroll).abs() > 0.5 {
                        self.sensor_scroll = next;
                        cx.request_redraw(layout.editor);
                    }
                }
            }
            Event::Key(ref k) => {
                if let Some(layout) = layout.as_ref()
                    && let Some(key @ (KeyName::PageUp | KeyName::PageDown)) = k.name.as_ref()
                {
                    let down = *key == KeyName::PageDown;
                    let page = layout.configurations.scroll_view.h * 0.8;
                    let moved = self.scroll_tune_fans(layout, if down { page } else { -page }).or_else(|| self.page_settings(layout, down));
                    if let Some(moved) = moved {
                        if moved {
                            cx.request_redraw_all();
                        }
                        return;
                    }
                    let count = match self.page {
                        Page::Overview => layout.overview_visible.len(),
                        Page::Fans => layout.f_visible.len(),
                        _ => 0,
                    } as isize;
                    if self.scroll_headers(layout, if *key == KeyName::PageUp { -count } else { count }) {
                        cx.request_redraw_all();
                        return;
                    }
                }
                if k.name == Some(KeyName::Tab) && !k.mods.ctrl && !k.mods.alt {
                    if let Some(old) = self.focus.focused()
                        && old.is_number()
                    {
                        self.apply_number_target(old);
                    }
                    let was_rail = self.focus.is_focused(T::Rail);
                    self.focus.tab(k.mods.shift);
                    if was_rail && !self.focus.is_focused(T::Rail) {
                        self.rail.focus(None);
                    } else if !was_rail && self.focus.is_focused(T::Rail) {
                        self.rail.enter();
                    }
                    self.update_ime(cx);
                    cx.request_redraw_all();
                    return;
                }
                if k.name == Some(KeyName::Escape) && !k.repeat {
                    if self.configurations_open() {
                        self.configuration_action(T::ConfigCancel);
                        if self.question.is_some() {
                            self.focus.key_used(); // show which answer Enter gives
                        } else {
                            self.set_focus(cx, None);
                        }
                        cx.request_redraw_all();
                        return;
                    }
                    if self.wizard.is_some() {
                        self.setup_action(T::SetupCancel, cx.now());
                        self.set_focus(cx, None);
                        cx.request_redraw_all();
                        return;
                    }
                    if self.focus.focused().is_some() {
                        self.set_focus(cx, None);
                        cx.request_redraw_all();
                        return;
                    }
                }
                let Some(t) = self.focus.focused() else { return };
                let Some(name) = k.name.as_ref() else { return };
                match t {
                    T::MoveFan(id) if self.organizing && matches!(name,KeyName::Up | KeyName::Down) => {
                        self.move_fan(id, *name == KeyName::Down);
                        cx.request_redraw_all();
                    }
                    T::Rail => match self.rail.key(name) {
                        rail::Outcome::Chose(id) => {
                            self.choose_rail(id);
                            cx.request_redraw_all();
                        }
                        rail::Outcome::Moved => cx.request_redraw_all(),
                        _ => {}
                    },
                    T::Profile(_) => {
                        if !k.repeat
                            && let Some(next) = mdshared_ui::segments::selector_key(
                                Some(self.cur_profile),
                                self.edit.profiles.len(),
                                name,
                            )
                        {
                            self.focus.key_used();
                            self.activate(cx, T::Profile(next));
                        }
                    }
                    T::Graph => {
                        self.focus.key_used();
                        if let Some(layout) = layout.as_ref() {
                            self.graph_event(cx, layout, &e);
                        }
                    }
                    T::ChipSource(i) => {
                        if !k.repeat && self.chips.get(i).is_some_and(|c| c.key(name, k.mods)) {
                            self.focus.key_used();
                            self.remove_mix_source(i);
                            cx.request_redraw_all();
                        }
                    }
                    t if self.hold_repeats(t) && button::key(name, k.mods) => {
                        self.focus.key_used();
                        if self.key_may_activate(t, layout.as_ref()) && self.hold_key(t, k.repeat, cx.now()) {
                            cx.timer_at(configurations::SAVE_TIMER, cx.now() + configurations::SAVE_AFTER);
                        }
                        cx.request_redraw_all();
                    }
                    t if t.is_button() && !k.repeat && button::key(name, k.mods)
                        && self.key_may_activate(t, layout.as_ref()) =>
                    {
                        self.focus.key_used();
                        self.activate(cx, t);
                    }
                    _ => {}
                }
            }
            Event::Resize { w, h } => {
                if w > 0.0 && h > 0.0 && !cx.hidden() {
                    self.arm_tick(cx);
                }
                if let Some(at) = self.place_changed(cx) {
                    cx.timer_at("place", at);
                }
                cx.request_redraw_all();
            }
            Event::Moved { .. } => {
                if let Some(at) = self.place_changed(cx) {
                    cx.timer_at("place", at);
                }
            }
            Event::Theme { dark } => {
                self.pal = ui::palette(dark, self.high_contrast);
                cx.set_dark(dark);
                self.apply_backdrop(cx);
                cx.request_redraw_all();
            }
            Event::Contrast(on) => {
                self.high_contrast = on;
                self.pal = ui::palette(self.pal.dark, on);
                self.apply_backdrop(cx);
                cx.request_redraw_all();
            }
            Event::Focus(focused) => {
                if !focused {
                    self.let_go();
                } else {
                    self.arm_tick(cx);
                    self.update_ime(cx);
                }
                cx.request_redraw_all();
            }
            Event::CloseRequested => self.request_close(cx),
            Event::MenuKey { .. } => {
                if self.page == Page::Curves
                    && self.focus.is_focused(T::Graph)
                    && let Some(layout) = layout.as_ref()
                {
                    self.graph_event(cx, layout, &e);
                }
            }
            _ => {}
        }
    }

    fn redraw_hover(&self, cx: &mut Cx<'_, Message>, layout: &Layout, t: T) {
        if let T::Caption(cap) = t {
            let rects = ui::caption_rects(layout.w);
            let i = match cap {
                Cap::Close => 0,
                Cap::Max => 1,
                Cap::Min => 2,
            };
            cx.request_redraw(rects[i]);
            return;
        }
        for r in layout.hover_rects(t) {
            if r.w > 0.0 {
                cx.request_redraw(r);
            }
        }
    }
}

fn sensors_changed(old: Option<&StatusBlock>, new: Option<&StatusBlock>) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            a.sensor_count != b.sensor_count
                || a.cpu_package.to_bits() != b.cpu_package.to_bits()
                || a.gpu_core.to_bits() != b.gpu_core.to_bits()
                || (0..(a.sensor_count.min(16) as usize))
                    .any(|i| a.sensors[i].value.to_bits() != b.sensors[i].value.to_bits())
        }
        _ => true,
    }
}

fn channel_changed(old: Option<&StatusBlock>, new: Option<&StatusBlock>, i: usize) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            let (a, b) = (&a.channels[i], &b.channels[i]);
            a.rpm != b.rpm
                || a.rpm_valid != b.rpm_valid
                || a.pwm_raw != b.pwm_raw
                || a.manual != b.manual
                || a.controlled != b.controlled
                || a.identify != b.identify
                || a.stalled != b.stalled
                || a.applied_duty.to_bits() != b.applied_duty.to_bits()
        }
        _ => true,
    }
}

/// The window's host configuration.
pub fn host_config(title: &str) -> HostConfig {
    let dark = platform::system_is_dark();
    HostConfig::new(title)
        .size(logic::W, logic::H)
        .min_size(logic::MIN_W, logic::MIN_H)
        .app_id("mdfan")
        .icon_png(ui::LOGO_PNG)
        .dark(dark)
        .background_from_env()
}

#[cfg(test)]
impl FanApp {
    pub fn add_for_test(&mut self, target: T, i: usize) { self.choose(target, i); }

    pub fn open_configurations_for_test(&mut self) {
        self.choose_rail(configurations::RAIL_ID);
    }

    pub fn configuration_action_for_test(&mut self, t: T, option: usize) {
        self.dds[T::ConfigList.dd_slot().unwrap()].select(option);
        self.configuration_action(t);
    }

    pub fn start_stop_for_test(&mut self) {
        self.go_to_page(Page::Fans);
        self.start_stop = true;
        self.sync_channels();
    }

    pub fn setup_press_for_test(&mut self, t: T, now: Instant) {
        self.setup_action(t, now);
    }

    pub fn setup_poll_for_test(&mut self, now: Instant) {
        self.status = self.source.poll();
        self.rebuild_overview();
        self.update_setup(now);
    }

    pub fn setup_select_for_test(&mut self, option: usize) {
        self.dds[T::SetupProfile.dd_slot().unwrap()].select(option);
    }

    /// Applies a single simulated poll at `now_ms`, updating histories, watches and the
    /// Overview model without a host loop.
    pub fn step_for_test(&mut self, block: Option<StatusBlock>, now_ms: u64) {
        self.status = block;
        self.record_samples(Instant::now(), now_ms);
        self.rebuild_overview_at(now_ms);
    }

    pub fn poll_for_test(&mut self, now_ms: u64) {
        let block = self.source.poll();
        self.step_for_test(block, now_ms);
    }

    pub fn show_history_rpm_for_test(&mut self) {
        self.dds[T::HistoryMetric.dd_slot().unwrap()].select(1);
        self.choose(T::HistoryMetric, 1);
        self.dds[T::HistoryRange.dd_slot().unwrap()].select(1);
        self.choose(T::HistoryRange, 1);
    }

    pub fn hover_history_for_test(&mut self, l: &Layout, fraction: f32) {
        self.history.hover = Some(l.history_plot.x + l.history_plot.w * fraction);
    }

    /// Sets the palette to light or dark with the brand accent, as the window uses it.
    pub fn set_theme_for_test(&mut self, dark: bool) {
        self.pal = ui::palette(dark, false);
    }

    /// Marks the config edited at `now_ms` (recomputes pending counts, rail badges and the
    /// Overview without drifting against the real wall clock).
    pub fn refresh_edits_for_test(&mut self, now_ms: u64) {
        self.pending = logic::pending(&self.saved, &self.edit);
        self.sync_rail();
        self.rebuild_overview_at(now_ms);
        self.sync_curves();
    }
}

/// What a target's activation asks of the window, besides a redraw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Effect {
    None,
    /// Start the engine's task (it needs the host's proxy).
    StartEngine,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::DemoStatus;
    use mdshared_text::Bitmap;

    fn editor(cfg: Config) -> FanApp {
        FanApp::new(cfg.clone(), false, None, Box::new(DemoStatus::new(cfg)), None)
    }

    #[test]
    fn demo_apply_drives_the_simulated_header_through_a_sync_curve() {
        let mut app = editor(Config::example());
        app.go_to_page(Page::Curves);
        app.choose(T::AddCurve, 1);
        app.store_number(T::CurveValue(1), 72.);
        app.choose(T::AddCurve, 5);
        app.store_number(T::CurveValue(0), -9.);
        app.choose(T::ChanProfile(0), app.cur_profile + 1);
        app.do_apply();
        assert!(app.errors.is_empty(), "{:?}", app.errors);
        assert_eq!(app.source.poll().unwrap().channels[0].applied_duty, 63.);
    }

    #[test]
    fn board_temperature_choices_are_distinct_from_files_and_offsets() {
        let id = BoardIdentity::from_strings("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2");
        let board = id.description.unwrap();
        // DemoStatus identifies as the eight-header MSI. Install the five-header
        // fixture after construction, as in the fan organization test.
        let mut app = editor(Config::example());
        app.board = id;
        app.saved = Config::generic_for(board);
        app.edit = app.saved.clone();
        app.sync_all();
        app.go_to_page(Page::Sensors);
        app.sync_sensor_editor();
        let add = T::AddSensor.dd_slot().unwrap();
        for (index, input) in fanctl_core::config::BOARD_INPUTS.into_iter().enumerate() {
            let choice = curve_types::SENSOR_TYPES.len() + index;
            assert_eq!(app.dds[add].value(choice), Some(&choice));
            app.choose(T::AddSensor, choice);
            assert_eq!(app.cur_sensor_sensor().unwrap().kind, SensorKind::BoardTemperature { input });
            assert_eq!(app.dds[2].selected(), Some(choice));
        }
        app.choose(T::AddSensor, 4);
        assert!(matches!(app.cur_sensor_sensor().unwrap().kind, SensorKind::File { .. }));
        app.choose(T::AddSensor, 5);
        assert!(matches!(app.cur_sensor_sensor().unwrap().kind, SensorKind::Offset { proportional: true, .. }));
        app.edit.validate_for_board(Some(board)).unwrap();
    }

    #[test]
    fn add_menus_create_editable_types_and_protect_curve_dependencies() {
        let mut app = editor(Config::example());
        app.go_to_page(Page::Curves);
        for kind in 0..7 {
            app.choose(T::AddCurve, kind);
            app.edit.validate().unwrap();
            assert_eq!(app.edit.channels, app.saved.channels);
            assert_eq!(Config::from_toml(&app.edit.to_toml()).unwrap(), app.edit);
            if kind == 5 {
                app.store_number(T::CurveValue(0), -12.);
                assert!(matches!(app.profile().unwrap().curve, fanctl_core::config::Curve::Sync {offset: -12, ..}));
            }
        }
        app.choose(T::CurveOperation, 4);
        let name = app.edit.profiles[1].name.clone();
        app.choose(T::CurveExtra, 0);
        assert_eq!(app.profile().unwrap().curve.inputs().nth(2), Some(name.as_str()));
        app.edit.validate().unwrap();
        app.choose(T::CurveExtra, 0);
        assert_eq!(app.profile().unwrap().curve.inputs().count(), 2);
        app.choose(T::CurveOperation, 2);
        app.select_profile(app.cur_profile - 1);
        assert!(!app.can_name_curve());
        let before = app.edit.clone();
        app.delete_curve();
        assert_eq!(app.edit, before);
        assert!(app.deletion_block.as_ref().unwrap().contains("curve "));
        app.go_to_page(Page::Sensors);
        app.choose(T::AddSensor, 3);
        app.store_number(T::SensorWindow, -7.);
        assert!(matches!(app.cur_sensor_sensor().unwrap().kind, SensorKind::Offset { degrees: -7.0, .. }));
        app.choose(T::AddSensor, 4);
        app.store_number(T::SensorWindow, 16.);
        assert!(matches!(app.cur_sensor_sensor().unwrap().kind, SensorKind::File { slot: 16 }));
        app.edit.validate().unwrap();
        app.do_revert();
        assert_eq!(app.edit, app.saved);
    }

    #[test]
    fn curves_copy_the_draft_without_moving_fans_and_revert_cleanly() {
        let mut app = editor(Config::example());
        app.go_to_page(Page::Curves);
        app.edit.profiles[0].speed_profile[0].1 = 41;
        let original = app.edit.profiles[0].clone();
        app.delete_curve();
        assert!(app.deletion_block.as_ref().unwrap().contains("CPU fan"));
        assert_eq!(app.edit.profiles[0], original);
        app.add_curve(true);
        let mut copy = app.profile().unwrap().clone();
        assert!(app.can_name_curve());
        assert_ne!(copy.name, original.name);
        copy.name.clone_from(&original.name);
        assert_eq!(copy, original);
        let slot = T::CurveName.text_slot().unwrap();
        app.texts[slot].field.field_mut().set_text("Spare");
        app.store_text(T::CurveName);
        assert_eq!(app.profile().unwrap().name, "Spare");
        assert_eq!(app.edit.channels, app.saved.channels);
        app.delete_curve();
        assert_eq!(app.edit.profiles.len(), app.saved.profiles.len());
        app.do_revert();
        assert_eq!(app.edit, app.saved);
        assert!(app.pending.is_empty());
    }

    #[test]
    fn empty_curve_list_can_be_rebuilt_and_copies_fit_utf8_names() {
        let mut cfg = Config::example();
        cfg.channels.clear();
        cfg.profiles.clear();
        let mut app = editor(cfg);
        app.go_to_page(Page::Curves);
        app.add_curve(false);
        assert_eq!(app.profile().unwrap().sensor, SOURCE_CPU_PACKAGE);
        app.delete_curve();
        assert!(app.profile().is_none());
        assert!(app.pending.is_empty());
        app.add_curve(false);
        app.edit.profiles[0].name = "温".repeat(10);
        app.add_curve(true);
        app.select_profile(0);
        app.add_curve(true);
        assert_ne!(app.edit.profiles[1].name, app.edit.profiles[2].name);
        app.edit.validate().unwrap();
    }

    #[test]
    fn deleting_a_sensor_requires_reassigning_curves_and_derived_inputs() {
        let mut app = editor(Config::example());
        app.go_to_page(Page::Sensors);
        app.select_sensor(0);
        app.remove_sensor();
        let reason = app.deletion_block.as_deref().unwrap();
        assert!(reason.contains("curve CPU") && reason.contains("sensor Case Temp"), "{reason}");
        assert_eq!(app.edit, app.saved);
        app.select_sensor(1);
        app.remove_sensor();
        assert!(app.deletion_block.as_deref().unwrap().contains("sensor Case Temp"));
        app.add_sensor();
        assert_eq!(app.edit.sensors.len(), app.saved.sensors.len() + 1);
        app.remove_sensor();
        assert_eq!(app.edit, app.saved);
        assert!(app.deletion_block.is_none());
    }

    #[test]
    fn deleting_a_middle_curve_preserves_the_next_curves_response_and_pending_label() {
        let mut cfg = Config::example();
        cfg.channels.clear();
        let mut app = editor(cfg);
        app.go_to_page(Page::Curves);
        app.select_profile(2);
        let function = app.profile().unwrap().function.clone();
        app.choose(T::ResponseKind, 1);
        app.select_profile(1);
        app.delete_curve();
        assert_eq!(app.cur_profile, 1);
        app.choose(T::ResponseKind, 0);
        assert_eq!(app.profile().unwrap().function, function);
        assert_eq!(app.pending.total(), 1);
        assert!(app.pending.edits[0].phrase.contains("Pump removed"));
    }

    /// A window that may start the engine (a real one), on a stopped engine.
    fn auto_start_app() -> FanApp {
        let mut app = FanApp::new(Config::example(), false, None, Box::new(DemoStatus::new(Config::example())), None)
            .with_auto_start(true);
        app.settings.demo = false;
        app.step_for_test(None, logic::unix_now_ms());
        assert_eq!(app.view, EngineView::Off);
        app
    }

    /// A layout short enough that Settings scrolls well past its first card (the cards lay out
    /// the same way at the minimum size, with less to scroll).
    const SHORT_H: f32 = 420.0;

    /// Settings scrolled to its end, with its layout.
    fn scrolled_settings(p: &mut Painter) -> (FanApp, Layout) {
        let mut app = FanApp::new(Config::example(), false, None, Box::new(DemoStatus::new(Config::example())), None)
            .with_configurations(None, fanctl_core::configurations::Name::default());
        app.go_to_page(Page::Settings);
        let l = Layout::compute(p, &app, logic::MIN_W, SHORT_H);
        assert!(l.window_settings.max_scroll > 200.0, "Settings must scroll: {}", l.window_settings.max_scroll);
        app.settings.scroll = l.window_settings.max_scroll;
        let l = Layout::compute(p, &app, logic::MIN_W, SHORT_H);
        (app, l)
    }

    #[test]
    fn dual_header_device_choice_is_visible_and_resets_profile() {
        let board = fanctl_core::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
        let cfg = Config::generic_for(board);
        let mut app = FanApp::new(cfg.clone(), false, None, Box::new(DemoStatus::new(cfg.clone())), None);
        app.go_to_page(Page::Fans);
        let mut wizard = crate::wizard::Wizard::new(board.headers, cfg);
        wizard.index = 3;
        wizard.step = crate::wizard::Step::Answer { tach: true };
        app.wizard = Some(wizard);
        let now = Instant::now();
        app.setup_press_for_test(T::SetupPrimary, now);
        let mut bmp = Bitmap::new(logic::MIN_W as u32, logic::MIN_H as u32);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let l = Layout::compute(&mut p, &app, logic::MIN_W, logic::MIN_H);
        assert!(app.enabled(T::SetupCaseFan, &l));
        let check = l.rect_of(T::SetupCaseFan).unwrap();
        assert!(check.x >= l.setup.tach.right() && check.right() <= l.setup.body.right());
        app.setup_press_for_test(T::SetupCaseFan, now);
        assert!(app.wizard.as_ref().unwrap().draft.channels[3].case_fan);
        assert_eq!(app.dds[T::SetupProfile.dd_slot().unwrap()].selected_value(), Some(&0));
        app.draw_all(&mut p, (logic::MIN_W, logic::MIN_H), false, true, |_, _| {});
    }

    #[test]
    fn a_key_does_not_activate_a_settings_control_scrolled_out_of_view() {
        let mut bmp = Bitmap::new(logic::MIN_W as u32, SHORT_H as u32);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let (app, l) = scrolled_settings(&mut p);
        let hidden = T::Backdrop(mdshared_app::backdrop::Backdrop::Mica);
        assert!(!l.window_settings.shows(l.rect_of(hidden).unwrap()), "Appearance is scrolled away");
        assert!(!app.key_may_activate(hidden, Some(&l)));
        assert!(app.key_may_activate(T::Repository, Some(&l)), "About is in view at the end");
    }

    #[test]
    fn settings_scrolls_only_while_shown_and_under_the_pointer() {
        let mut bmp = Bitmap::new(logic::MIN_W as u32, SHORT_H as u32);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let (mut app, l) = scrolled_settings(&mut p);
        let end = app.settings.scroll;
        let view = l.window_settings.view;
        // The wheel outside the cards (over the rail) leaves the page alone; over them it scrolls.
        app.pointer = Some((l.rail.cx(), l.rail.cy()));
        assert!(!app.wheel_settings(&l, 120.0));
        app.pointer = Some((view.cx(), view.cy()));
        assert!(app.wheel_settings(&l, 120.0));
        assert!(app.settings.scroll < end);
        app.settings.scroll = end;
        // Configurations covers Settings: neither the wheel nor Page Up/Down reach the hidden page,
        // and its offset survives against the Configurations layout.
        app.choose_rail(configurations::RAIL_ID);
        assert!(app.configurations_open() && app.page == Page::Settings);
        let covered = Layout::compute(&mut p, &app, logic::MIN_W, SHORT_H);
        assert!(!app.wheel_settings(&covered, 120.0));
        assert_eq!(app.page_settings(&covered, false), None);
        assert_eq!(app.settings.scroll, end, "the hidden offset is kept");
    }

    /// The first look at a stopped engine starts it, once: a tray Exit later, with the window
    /// still open, is a deliberate stop that the window leaves alone.
    #[test]
    fn a_tray_exit_after_the_window_opened_does_not_start_the_engine_again() {
        let mut app = auto_start_app();
        assert!(app.auto_start_due(false), "a stopped engine is started when the window opens");
        // The engine comes up, runs, and is exited from the tray.
        let now = logic::unix_now_ms();
        let mut demo = DemoStatus::new(Config::example());
        let mut block = demo.poll().unwrap();
        block.unix_ms = now;
        app.step_for_test(Some(block), now);
        assert!(app.view.alive());
        block.state = fanctl_core::status::EngineState::Stopped as u32;
        block.set_message("exit from the tray; every fan is on BIOS control");
        app.step_for_test(Some(block), now + 1000);
        assert_eq!(app.view, EngineView::Off);
        assert!(!app.auto_start_due(false), "the stop stays a stop");
        assert!(!app.starting);
    }

    #[test]
    fn the_setting_the_demo_and_update_work_keep_the_engine_stopped() {
        let mut app = auto_start_app();
        app.settings.prefs.start_engine_on_open = false;
        assert!(!app.auto_start_due(false));
        let mut app = auto_start_app();
        app.settings.demo = true;
        assert!(!app.auto_start_due(false));
        let mut app = auto_start_app().with_auto_start(false);
        assert!(!app.auto_start_due(false), "a smoke run or the demo launch");
        let mut app = auto_start_app();
        assert!(!app.auto_start_due(true), "Setup or a helper is running");
        let mut app = auto_start_app();
        app.show_update_record_for_test("version=9.9.9\r\nexit=1\r\n");
        app.settings.result_at_start = true;
        assert!(!app.auto_start_due(false), "a failed update shown at start");
        // Decided once: a later look does not start it either.
        assert!(!app.auto_start_due(false));
    }

    /// The pending-release chip reads whole in the compact fan card, where chips are narrowest.
    #[test]
    fn the_pending_release_chip_fits_the_compact_fan_row() {
        let mut bmp = Bitmap::new(16, 16);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let cols = logic::fan_cols(Rect::new(0.0, 0.0, 600.0, 22.0));
        assert!(p.measure(Face::Ui, 11.5, logic::RELEASE_PENDING) <= cols.chip_w - 16.0);
    }

    /// The pending caption and the longest summary share the fan card's head at the minimum
    /// window without overlapping.
    #[test]
    fn the_pending_fan_card_caption_fits_beside_the_summary_at_the_minimum_window() {
        let mut app = FanApp::new(Config::example(), false, None, Box::new(DemoStatus::new(Config::example())), None)
            .with_configurations(None, fanctl_core::configurations::Name::default());
        app.poll_for_test(logic::unix_now_ms());
        app.go_to_page(Page::Overview);
        let mut bmp = Bitmap::new(16, 16);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let head = Layout::compute(&mut p, &app, logic::MIN_W, logic::MIN_H).fan_head;
        let caption = logic::fan_card_caption(Some((1, 8)), true);
        let caption_w = p.measure(Face::Semibold, 11.0, &caption);
        for summary in ["Header ownership unconfirmed", "Check header ownership", "8 of 8 on mdfan control"] {
            assert!(caption_w + 16.0 + p.measure(Face::Ui, 12.0, summary) <= head.w, "{summary}");
        }
    }

    /// With no engine and every header of the board in the hand-back record, the banner that
    /// names them all keeps its action inside the bar and the Overview inside the minimum window.
    #[test]
    fn the_longest_hand_back_banner_fits_the_minimum_window() {
        let all = (1u32 << fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI.headers.len()) - 1;
        let demo = DemoStatus::new(Config::example()).with_hand_back(Ok(all));
        let mut app = FanApp::new(Config::example(), false, None, Box::new(demo), None)
            .with_configurations(None, fanctl_core::configurations::Name::default());
        app.step_for_test(None, logic::unix_now_ms());
        let bar = app.overview.banner.clone().unwrap();
        assert!(bar.message.starts_with("CPU_FAN, PUMP_FAN, SYS_FAN1,"), "{}", bar.message);
        assert!(bar.message.contains(", and SYS_FAN6 may still be under manual control."));
        let (w, h) = (logic::MIN_W, logic::MIN_H);
        let mut bmp = Bitmap::new(w as u32, h as u32);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let l = Layout::compute(&mut p, &app, w, h);
        let action = l.banner_action.expect("the Start the engine button is laid out");
        assert!(l.banner.contains(action.x, action.y) && l.banner.contains(action.right() - 0.5, action.bottom() - 0.5));
        assert!(l.tiles[0].y >= l.banner.bottom(), "the banner runs into the tiles");
        assert!(l.fan_card.bottom() <= h, "the fan card is pushed past the window");
    }

    /// The window reads the hand-back record only while the engine is off, and forgets it once
    /// an engine publishes.
    #[test]
    fn the_hand_back_record_is_read_only_while_the_engine_is_off() {
        let demo = DemoStatus::new(Config::example()).with_hand_back(Ok(1 << 6));
        let mut app = FanApp::new(Config::example(), false, None, Box::new(demo), None)
            .with_configurations(None, fanctl_core::configurations::Name::default());
        let now = logic::unix_now_ms();
        app.poll_for_test(now);
        assert!(app.hand_back.is_none());
        assert!(app.overview.banner.is_none());
        app.step_for_test(None, now + 1000);
        assert!(matches!(app.hand_back, Some((Ok(64), _))));
        assert!(app.overview.banner.as_ref().unwrap().message.starts_with("SYS_FAN5 may still be under manual control."));
        app.poll_for_test(now + 2000);
        assert!(app.hand_back.is_none());
    }

    /// At the host's minimum window and at the default size, every page's cards and controls
    /// stay inside the window and clear of the footer band.
    #[test]
    fn only_direct_gpu_curves_offer_nvidia_control() {
        let mut app = FanApp::new(Config::example(), false, None, Box::new(DemoStatus::new(Config::example())), None);
        app.go_to_page(Page::Curves);
        let mut bmp = Bitmap::new(logic::MIN_W as u32, logic::MIN_H as u32);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let l = Layout::compute(&mut p, &app, logic::MIN_W, logic::MIN_H);
        assert!(!app.enabled(T::NvidiaFans, &l));
        app.edit.profiles[0].sensor = "gpu_core".into();
        app.sync_all();
        let l = Layout::compute(&mut p, &app, logic::MIN_W, logic::MIN_H);
        assert!(app.enabled(T::NvidiaFans, &l));
        assert!(l.nvidia.x >= l.left + 78.0 && l.nvidia.right() < l.add_curve.x);
        assert_eq!(app.plain_target(&l, l.nvidia.cx(), l.nvidia.cy()), Some(T::NvidiaFans));
        app.add_curve(true);
        app.edit.nvidia_profile = Some(app.profile().unwrap().name.clone());
        assert!(!app.can_name_curve());
        let before = app.edit.clone();
        app.delete_curve();
        assert_eq!(app.edit, before);
        assert!(app.deletion_block.as_deref().unwrap().contains("NVIDIA GPU 0"));
        app.draw_all(&mut p, (logic::MIN_W, logic::MIN_H), false, true, |_, _| {});
    }

    #[test]
    fn the_minimum_window_lays_nothing_over_the_footer() {
        let mut app = FanApp::new(
            Config::example(),
            false,
            None,
            Box::new(DemoStatus::new(Config::example())),
            None,
        ).with_configurations(None, fanctl_core::configurations::Name::default());
        let mut demo = DemoStatus::new(Config::example());
        let now = logic::unix_now_ms();
        for k in 0..10 {
            let block = demo.poll();
            app.step_for_test(block, now + k * 1000);
        }
        // Pending edits so the footer buttons are laid out too.
        app.edit.profiles[2].speed_profile[4].1 = 60;
        app.refresh_edits_for_test(now + 10_000);

        for (w, h) in [(logic::MIN_W, logic::MIN_H), (logic::W, logic::H)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            app.choose_rail(configurations::RAIL_ID);
            assert!(app.configurations_open());
            let rail_layout = Layout::compute(&mut p, &app, w, h);
            let settings = Page::Settings.index() as u32;
            let settings_index = app.rail.index_of(settings).unwrap();
            let settings_row = rail_layout.rail_rows[settings_index];
            assert_eq!(app.rail.id_at(0), Some(configurations::RAIL_ID));
            assert!(settings_row.bottom() <= h);
            for row in &rail_layout.rail_rows[..settings_index] {
                assert!(row.bottom() <= settings_row.y);
            }
            app.choose_rail(settings);
            assert_eq!(app.page, Page::Settings);
            assert!(!app.configurations_open());
            for page in Page::ALL {
                app.go_to_page(page);
                let l = Layout::compute(&mut p, &app, w, h);
                match page {
                    Page::Overview => {
                        assert!(l.fan_card.bottom() <= h, "{w}x{h} overview fan_card past bottom");
                        assert!(l.fan_card.y >= l.tiles.last().unwrap().bottom(), "{w}x{h} tiles hit fan card");
                    }
                    Page::Curves => {
                        assert!(!app.enabled(T::Import, &l));
                        for t in [T::AddCurve, T::DuplicateCurve, T::DeleteCurve] {
                            let r = l.rect_of(t).unwrap();
                            assert_eq!(app.plain_target(&l, r.cx(), r.cy()), Some(t));
                            assert!(r.bottom() <= l.selector.y.max(l.profile_picker.y));
                        }
                        assert!(l.add_curve.right() < l.duplicate_curve.x && l.duplicate_curve.right() < l.delete_curve.x);
                        assert!(l.plot_card.bottom() <= l.settings.y, "{w}x{h} plot hits settings");
                        assert!(l.settings.bottom() <= l.footer_top, "{w}x{h} settings hit footer");
                        assert!(l.apply.bottom() <= h && l.revert.right() <= l.apply.x);
                    }
                    Page::Sensors => {
                        assert_eq!(app.plain_target(&l, l.remove_sensor.cx(), l.remove_sensor.cy()), Some(T::RemoveSensor));
                        assert!(l.add_sensor.right() < l.remove_sensor.x && l.remove_sensor.right() < l.list.right());
                        assert_eq!(l.add_sensor.y, l.remove_sensor.y);
                        assert!(l.history_card.bottom() < l.list.y && l.history_card.bottom() < l.editor.y);
                        assert!(l.history_series.right() <= l.history_metric.x);
                        assert!(l.history_metric.right() <= l.history_range.x);
                        assert!(l.history_range.right() < l.history_card.right());
                        assert!(l.list.bottom() <= l.footer_top, "{w}x{h} sensor list hits footer");
                        assert!(l.editor.bottom() <= l.footer_top, "{w}x{h} sensor editor hits footer");
                        assert!(l.add_sensor.bottom() <= l.list.bottom());
                    }
                    Page::Fans => {
                        assert!(l.f_card.bottom() <= l.f_note.y, "{w}x{h} fans card hits note");
                        assert!(l.f_card.bottom() <= l.footer_top, "{w}x{h} fans card hits footer");
                        assert_eq!(l.f_visible.len(), app.headers().len());
                        for i in l.f_visible.clone() {
                            assert!(l.c_min[i].bottom() <= l.f_card.bottom());
                            let checkbox = l.rect_of(T::NoTach(i as u8)).unwrap();
                            assert!(app.enabled(T::NoTach(i as u8), &l));
                            assert!(checkbox.x >= l.c_min[i].right());
                            assert!(checkbox.right() <= l.c_reading[i].x);
                            assert!(l.c_identify[i].is_none_or(|button| button.right() <= checkbox.x));
                        }
                    }
                    Page::Settings => {
                        // The cards scroll: at the end of the page About ends inside the window.
                        let s = &l.window_settings;
                        assert!(s.max_scroll >= 0.0 && s.view.bottom() <= h);
                        app.settings.scroll = s.max_scroll;
                        let end = Layout::compute(&mut p, &app, w, h);
                        assert!(end.window_settings.about.bottom() <= h, "{w}x{h}: About past the bottom");
                        if s.max_scroll > 0.0 {
                            assert!(end.window_settings.about.bottom() >= end.window_settings.view.bottom() - 17.0);
                        }
                        app.settings.scroll = 0.0;
                        assert!(l.window_settings.appearance.bottom() <= l.window_settings.engine.y);
                        assert!(l.window_settings.engine.bottom() <= l.window_settings.updates.y);
                        let start = l.rect_of(T::StartEngineOnOpen).unwrap();
                        assert!(l.window_settings.engine.contains(start.cx(), start.cy()));
                        let last = l.rect_of(T::SignIn(4)).unwrap();
                        let seconds = l.rect_of(T::SignInSeconds).unwrap();
                        let set = l.rect_of(T::SetSignIn).unwrap();
                        assert!(last.right() + 62. <= seconds.x && seconds.right() < set.x, "{w}x{h}");
                        assert!(set.bottom() < s.engine.bottom() && set.right() == start.right());
                        assert!(start.bottom() < seconds.y);
                        assert_eq!(start.right(), l.rect_of(T::CheckUpdates).unwrap().right());
                        assert!(l.window_settings.appearance.bottom() <= l.window_settings.updates.y);
                        assert!(l.window_settings.updates.bottom() <= l.window_settings.configuration.y);
                        assert!(l.window_settings.configuration.bottom() <= l.window_settings.about.y);
                        let automatic = l.rect_of(T::AutoUpdates).unwrap();
                        let check = l.rect_of(T::CheckUpdates).unwrap();
                        assert_eq!(automatic.cy(), check.cy());
                        assert!(automatic.right() < check.x);
                        let import = l.rect_of(T::Import).unwrap();
                        assert!(l.window_settings.configuration.contains(import.cx(), import.cy()));
                        assert_eq!(app.plain_target(&l, import.cx(), import.cy()), Some(T::Import));
                    }
                }
            }
        }
    }
}
