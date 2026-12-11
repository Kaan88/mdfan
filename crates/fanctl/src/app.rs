//! The window: four sections over one config, live values from the status source, and the
//! Apply/Revert footer. The models are plain state; [`FanApp::draw_all`] paints a whole frame
//! from them (the host cuts it to the damage), and events change the models and ask for the
//! redraw of what changed — the value cells only on the 1 s tick, the graph only during a
//! drag. The process exits when the window closes.

use std::time::Duration;

use fanctl_core::config::{
    config_path, save_atomic, Config, CustomSensor, FunctionKind, MixFunction, SensorKind,
    SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE,
};
use fanctl_core::status::StatusBlock;
use mdshared_ui::chrome::{self, WinButton};
use mdshared_ui::controls::button::{self, Button, Kind, Look as ButtonLook};
use mdshared_ui::controls::chip::{self, Chip};
use mdshared_ui::controls::field::{self, FramedField};
use mdshared_ui::controls::number::{self, NumberField};
use mdshared_ui::dropdown::{self, Dropdown, Look as DropdownLook};
use mdshared_ui::focus::Focus;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::host::{App, Button as MouseButton, Config as HostConfig, Cx, Event};
use mdshared_ui::keys::KeyName;
use mdshared_ui::press::{self, Armed};
use mdshared_ui::segments;
use mdshared_ui::textfield::{FieldInput, FieldOutcome};
use mdshared_ui::theme::{DARK, LIGHT, Palette};
use mdshared_ui::window;

use crate::logic;
use crate::shm::StatusSource;

/// The window's size (logical px).
pub const W: f32 = 900.0;
pub const H: f32 = 640.0;
const PAD: f32 = 16.0;
/// Row pitch of the Overview's channel table.
const ROW_H: f32 = 24.0;
const TEMP_ROW_H: f32 = 22.0;
/// The labelled widgets' height (fields and buttons).
const FIELD_H: f32 = field::HEIGHT;
const DROPDOWN_H: f32 = dropdown::DROPDOWN_H;

/// The four pages, in the segment bar's order.
const SECTIONS: [&str; 4] = ["Overview", "Curves", "Sensors", "Channels"];
const OVERVIEW: usize = 0;
const CURVES: usize = 1;
const SENSORS: usize = 2;
const CHANNELS: usize = 3;

/// One field-input timer per field (the toolkit shares one name by default).
const CHAN_NAME_TIMERS: [&str; 8] =
    ["chan-name-0", "chan-name-1", "chan-name-2", "chan-name-3", "chan-name-4", "chan-name-5", "chan-name-6", "chan-name-7"];
const CHAN_MIN_TIMERS: [&str; 8] =
    ["chan-min-0", "chan-min-1", "chan-min-2", "chan-min-3", "chan-min-4", "chan-min-5", "chan-min-6", "chan-min-7"];

/// Every Tab stop and every hit-testable thing of the window.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum T {    /// A caption button of the title row (`chrome::WinButton` is not `Hash`).
    Caption(Cap),
    Seg(usize),
    Graph,
    ProfileDd,
    CurveSensorDd,
    FTypeDd,
    Deviance,
    Delay,
    StepMax,
    StepMaxDec,
    StepMin,
    SensorRow(usize),
    AddSensor,
    RemoveSensor,
    SensorName,
    KindDd,
    SourceDd,
    MixFnDd,
    Window,
    AddSource,
    ChanName(usize),
    ChanProfile(usize),
    ChanMin(usize),
    Apply,
    Revert,
}

/// The three caption buttons, in `T` (the toolkit's `WinButton` derives no `Hash`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cap {
    Close,
    Max,
    Min,
}

impl From<Cap> for WinButton {
    fn from(cap: Cap) -> WinButton {
        match cap {
            Cap::Close => WinButton::Close,
            Cap::Max => WinButton::Max,
            Cap::Min => WinButton::Min,
        }
    }
}

impl T {
    /// The number fields commit their typed text when the keyboard leaves them.
    fn is_number(self) -> bool {
        matches!(
            self,
            T::Deviance
                | T::Delay
                | T::StepMax
                | T::StepMaxDec
                | T::StepMin
                | T::Window
                | T::ChanMin(_)
        )
    }
}

/// Every rectangle of the current frame, as [`FanApp::draw_all`] laid it out. Events use the
/// rectangles the last frame computed (`FanApp::layout`).
#[derive(Clone)]
pub struct Layout {
    /// The window's size (the caption buttons sit at the width's right; menus fit the page).
    win_w: f32,
    win_h: f32,
    segs: Vec<Rect>,
    bar: Rect,
    apply: Rect,
    revert: Rect,
    footer_line: Rect,
    errors: Rect,
    // Overview
    engine: Rect,
    temp_rows: Vec<Rect>,
    chan_head: Rect,
    chan_rows: [Rect; 8],
    col_name: f32,
    col_profile: f32,
    col_target_r: f32,
    col_applied_r: f32,
    col_pwm_r: f32,
    col_rpm_r: f32,
    col_mode_r: f32,
    /// Where the live cells of a channel row start (the partial redraws of a tick).
    values_x: f32,
    // Curves
    profile_dd: Rect,
    graph: Rect,
    plot: Rect,
    sensor_dd: Rect,
    ftype_dd: Rect,
    deviance: Rect,
    delay: Rect,
    smax: Rect,
    smaxdec: Rect,
    smin: Rect,
    // Sensors
    sensor_rows: Vec<Rect>,
    add_sensor: Rect,
    remove_sensor: Rect,
    s_name: Rect,
    s_kind: Rect,
    s_source: Rect,
    s_mixfn: Rect,
    s_window: Rect,
    s_chips: Vec<Rect>,
    s_add_source: Rect,
    // Channels
    c_head: Rect,
    c_name: [Rect; 8],
    c_profile: [Rect; 8],
    c_min: [Rect; 8],
}

impl Layout {
    #[allow(clippy::too_many_arguments)] // one function, one layout: every rect of the window
    pub fn compute(
        p: &mut Painter,
        w: f32,
        h: f32,
        temp_count: usize,
        sensor_count: usize,
        chip_labels: &[String],
    ) -> Layout {
        let content_top = 46.0 + 28.0 + 12.0;
        let content_bottom = h - 78.0;
        let content = Rect::new(0.0, content_top, w, (content_bottom - content_top).max(0.0));

        let bar = Rect::new(PAD, 46.0, segments::bar_width(p, &SECTIONS), 28.0);
        let segs = segments::selector_rects(p, bar, &SECTIONS);

        let apply = Rect::new(w - PAD - 88.0, h - 44.0, 88.0, 32.0);
        let revert = Rect::new(apply.x - 96.0, apply.y, 88.0, 32.0);
        let footer_line = Rect::new(PAD, apply.y, (revert.x - PAD - 16.0).max(0.0), 32.0);
        let errors = Rect::new(PAD, apply.y - 32.0, w - 2.0 * PAD, 28.0);

        // Overview: the engine line, the temperatures, the channel table.
        let engine = Rect::new(PAD, content_top + 2.0, w - 2.0 * PAD, 20.0);
        let temp_y = engine.bottom() + 8.0;
        let temp_rows = (0..temp_count)
            .map(|i| Rect::new(PAD, temp_y + TEMP_ROW_H * i as f32, w - 2.0 * PAD, TEMP_ROW_H))
            .collect::<Vec<_>>();
        let chan_head = Rect::new(
            PAD,
            temp_rows.last().map_or(temp_y, |r| r.bottom()) + 10.0,
            w - 2.0 * PAD,
            16.0,
        );
        let chan_rows = std::array::from_fn(|i| {
            Rect::new(PAD, chan_head.bottom() + ROW_H * i as f32, w - 2.0 * PAD, ROW_H)
        });
        let col_name = PAD + 4.0;
        let col_profile = col_name + 168.0;
        let col_target_r = col_profile + 118.0;
        let col_applied_r = col_target_r + 68.0;
        let col_pwm_r = col_applied_r + 68.0;
        let col_rpm_r = col_pwm_r + 76.0;
        let col_mode_r = col_rpm_r + 76.0;
        let values_x = col_target_r - 56.0;

        // Curves: the profile row, the graph, the sensor and function fields below it.
        let graph_y = content_top + 38.0;
        let graph_h = 280.0;
        let graph = Rect::new(PAD, graph_y, w - 2.0 * PAD, graph_h);
        let plot = Rect::new(graph.x + 38.0, graph.y + 10.0, graph.w - 50.0, graph.h - 34.0);
        let fields_y = graph.bottom() + 24.0;
        let profile_dd = Rect::new(90.0, content_top + 2.0, 180.0, DROPDOWN_H);
        let sensor_dd = Rect::new(90.0, fields_y, 160.0, DROPDOWN_H);
        let ftype_dd = Rect::new(330.0, fields_y, 130.0, DROPDOWN_H);
        let deviance = Rect::new(470.0, fields_y, 120.0, FIELD_H);
        let delay = Rect::new(606.0, fields_y, 90.0, FIELD_H);
        let row2 = fields_y + 58.0;
        let smax = Rect::new(330.0, row2, 120.0, FIELD_H);
        let smaxdec = Rect::new(470.0, row2, 120.0, FIELD_H);
        let smin = Rect::new(606.0, row2, 90.0, FIELD_H);

        // Sensors: the list on the left, the selected sensor's editor on the right.
        let list_w = 220.0;
        let sensor_rows = (0..sensor_count)
            .map(|i| Rect::new(PAD, content_top + 4.0 + 30.0 * i as f32, list_w, 26.0))
            .collect::<Vec<_>>();
        let list_bottom = sensor_rows.last().map_or(content_top, |r| r.bottom());
        let add_sensor = Rect::new(PAD, (list_bottom + 10.0).min(content.bottom() - 40.0), 100.0, 32.0);
        let remove_sensor = Rect::new(add_sensor.right() + 12.0, add_sensor.y, 108.0, 32.0);
        let ex = PAD + list_w + 34.0;
        let s_name = Rect::new(ex + 70.0, content_top + 2.0, 240.0, FIELD_H);
        let s_kind = Rect::new(ex + 70.0, s_name.bottom() + 16.0, 200.0, DROPDOWN_H);
        let s_source = Rect::new(ex + 70.0, s_kind.bottom() + 18.0, 240.0, DROPDOWN_H);
        let s_mixfn = s_source;
        let s_window = Rect::new(ex + 70.0, s_source.bottom() + 24.0, 120.0, FIELD_H);
        let mut s_chips = Vec::new();
        let mut s_add_source = Rect::new(0.0, 0.0, 0.0, 0.0);
        if !chip_labels.is_empty() {
            let mut x = ex + 70.0;
            let mut y = s_source.bottom() + 18.0;
            for label in chip_labels {
                let cw = Chip::new(label.as_str()).removable().width(p);
                if x + cw > w - PAD && cw < w - 2.0 * PAD - ex {
                    x = ex + 70.0;
                    y += chip::HEIGHT + 6.0;
                }
                s_chips.push(Rect::new(x, y, cw, chip::HEIGHT));
                x += cw + 6.0;
            }
            s_add_source = Rect::new((x + 8.0).min(w - PAD - 170.0), y, 170.0, DROPDOWN_H);
        }

        // Channels: one row per header.
        let c_head = Rect::new(PAD, content_top + 6.0, w - 2.0 * PAD, 16.0);
        let row_pitch = 44.0;
        let c_name = std::array::from_fn(|i| {
            Rect::new(48.0, c_head.bottom() + 8.0 + row_pitch * i as f32, 190.0, FIELD_H)
        });
        let c_profile = std::array::from_fn(|i| Rect::new(256.0, c_name[i].y + 2.0, 220.0, DROPDOWN_H));
        let c_min = std::array::from_fn(|i| Rect::new(496.0, c_name[i].y, 110.0, FIELD_H));

        Layout {
            win_w: w,
            win_h: h,
            segs,
            bar,
            apply,
            revert,
            footer_line,
            errors,
            engine,
            temp_rows,
            chan_head,
            chan_rows,
            col_name,
            col_profile,
            col_target_r,
            col_applied_r,
            col_pwm_r,
            col_rpm_r,
            col_mode_r,
            values_x,
            profile_dd,
            graph,
            plot,
            sensor_dd,
            ftype_dd,
            deviance,
            delay,
            smax,
            smaxdec,
            smin,
            sensor_rows,
            add_sensor,
            remove_sensor,
            s_name,
            s_kind,
            s_source,
            s_mixfn,
            s_window,
            s_chips,
            s_add_source,
            c_head,
            c_name,
            c_profile,
            c_min,
        }
    }
}

/// Everything the window keeps: the edit state over the config, the widgets, the status.
pub struct FanApp {
    pub pal: Palette,
    /// Which page the segment bar shows.
    pub section: usize,
    // The edit state.
    saved: Config,
    pub edit: Config,
    /// The config file did not exist: Apply would create it.
    pub fresh: bool,
    /// The config file is there but did not parse: shown until a save succeeds.
    pub load_error: Option<String>,
    pub errors: Vec<String>,
    pub dirty: bool,
    // Selections.
    pub cur_profile: usize,
    pub cur_sensor: Option<usize>,
    // The status.
    source: Box<dyn StatusSource>,
    pub status: Option<StatusBlock>,
    tick_armed: bool,
    // The graph.
    drag: Option<usize>,
    hover_point: Option<usize>,
    sel_point: Option<usize>,
    /// The number field whose text part holds a press (its release ends the selection drag).
    text_press: Option<T>,
    // Widgets: the curve editor.
    profile_dd: Dropdown<usize>,
    curve_sensor_dd: Dropdown<usize>,
    ftype_dd: Dropdown<u8>,
    nf_deviance: NumberField,
    nf_delay: NumberField,
    nf_smax: NumberField,
    nf_smaxdec: NumberField,
    nf_smin: NumberField,
    in_deviance: FieldInput,
    in_delay: FieldInput,
    in_smax: FieldInput,
    in_smaxdec: FieldInput,
    in_smin: FieldInput,
    // Widgets: the sensor editor.
    kind_dd: Dropdown<u8>,
    mixfn_dd: Dropdown<u8>,
    source_dd: Dropdown<usize>,
    add_source_dd: Dropdown<usize>,
    s_name: FramedField,
    in_s_name: FieldInput,
    nf_window: NumberField,
    in_window: FieldInput,
    chips: Vec<Chip>,
    // Widgets: the channels.
    c_name: [FramedField; 8],
    in_c_name: [FieldInput; 8],
    c_profile: [Dropdown<u8>; 8],
    c_min: [NumberField; 8],
    in_c_min: [FieldInput; 8],
    // Footer and shared state.
    apply_btn: Button,
    revert_btn: Button,
    pressed: Armed<T>,
    focus: Focus<T>,
    pub layout: Option<Layout>,
    pointer: Option<(f32, f32)>,
    hover_seg: Option<usize>,
    hover_target: Option<T>,
    /// The number field the pointer is over, and which of its parts.
    hover_num: Option<(T, number::Hit)>,
    /// The wheel remainder kept for the focused field's next turn (touchpads send fractions).
    wheel_rem: f32,
    /// The last cursor the window asked for, so it is told only on a change.
    last_cursor: mdshared_ui::cursor::Cursor,
    /// The system's contrast theme is on: high-contrast palettes and looks.
    high_contrast: bool,
    /// The system's caret-blink time; `None` when the system disables blinking.
    blink: Option<Duration>,
    /// `--seconds N`: when the window closes itself (a smoke run).
    seconds: Option<u64>,
    // The window's place between runs: the toolkit's saver over our settings file.
    place_path: Option<std::path::PathBuf>,
    place_value: Option<String>,
    saver: mdshared_ui::window_state::Saver,
}

impl FanApp {
    pub fn new(
        saved: Config,
        fresh: bool,
        load_error: Option<String>,
        source: Box<dyn StatusSource>,
        seconds: Option<u64>,
    ) -> FanApp {
        let dark = mdshared_ui::platform::system_is_dark();
        let mut app = FanApp {
            pal: if dark { DARK } else { LIGHT },
            section: OVERVIEW,
            saved: saved.clone(),
            edit: saved,
            fresh,
            load_error,
            errors: Vec::new(),
            dirty: false,
            cur_profile: 0,
            cur_sensor: None,
            source,
            status: None,
            tick_armed: false,
            drag: None,
            hover_point: None,
            sel_point: None,
            text_press: None,
            profile_dd: Dropdown::new(Vec::<(usize, String)>::new(), 0),
            curve_sensor_dd: Dropdown::new(Vec::<(usize, String)>::new(), 0),
            ftype_dd: Dropdown::new(vec![(0u8, "Standard"), (1, "Identity")], 0),
            nf_deviance: NumberField::new(0.0, 20.0, 0.5, 2.0).decimals(1),
            nf_delay: NumberField::new(0.0, 255.0, 1.0, 3.0),
            nf_smax: NumberField::new(1.0, 100.0, 1.0, 4.0),
            nf_smaxdec: NumberField::new(0.0, 100.0, 1.0, 2.0),
            nf_smin: NumberField::new(1.0, 100.0, 1.0, 1.0),
            in_deviance: FieldInput::new().timer_name("nf-deviance"),
            in_delay: FieldInput::new().timer_name("nf-delay"),
            in_smax: FieldInput::new().timer_name("nf-step-max"),
            in_smaxdec: FieldInput::new().timer_name("nf-step-max-dec"),
            in_smin: FieldInput::new().timer_name("nf-step-min"),
            kind_dd: Dropdown::new(vec![(0u8, "Time average"), (1, "EMA"), (2, "Mix")], 0),
            mixfn_dd: Dropdown::new(
                vec![(0u8, "Min"), (1, "Max"), (2, "Delta"), (3, "Avg"), (4, "Sum")],
                3,
            ),
            source_dd: Dropdown::new(Vec::<(usize, String)>::new(), 0),
            add_source_dd: Dropdown::new(Vec::<(usize, String)>::new(), 0),
            s_name: FramedField::new(),
            in_s_name: FieldInput::new().timer_name("sensor-name"),
            nf_window: NumberField::new(1.0, 300.0, 1.0, 20.0),
            in_window: FieldInput::new().timer_name("nf-window"),
            chips: Vec::new(),
            c_name: std::array::from_fn(|_| FramedField::new()),
            in_c_name: std::array::from_fn(|i| FieldInput::new().timer_name(CHAN_NAME_TIMERS[i])),
            c_profile: std::array::from_fn(|_| Dropdown::new(vec![(0u8, "BIOS")], 0)),
            c_min: std::array::from_fn(|_| NumberField::new(0.0, 100.0, 1.0, 0.0)),
            in_c_min: std::array::from_fn(|i| FieldInput::new().timer_name(CHAN_MIN_TIMERS[i])),
            apply_btn: Button::new("Apply", Kind::Primary),
            revert_btn: Button::new("Revert", Kind::Secondary),
            pressed: Armed::new(),
            focus: Focus::new(),
            layout: None,
            pointer: None,
            hover_seg: None,
            hover_target: None,
            hover_num: None,
            wheel_rem: 0.0,
            last_cursor: mdshared_ui::cursor::Cursor::Default,
            high_contrast: false,
            blink: mdshared_ui::platform::caret_blink_time(),
            seconds,
            place_path: None,
            place_value: None,
            saver: mdshared_ui::window_state::Saver::new(),
        };
        app.sync_all();
        app
    }

    /// Keeps the window's place between runs, in our own settings file.
    pub fn with_place(mut self, path: Option<std::path::PathBuf>) -> FanApp {
        if let Some(path) = &path
            && let Ok(Some(text)) = mdshared_app::settings::read(path)
        {
            for (key, value) in mdshared_app::settings::pairs(&text) {
                if key == "place" {
                    self.place_value = Some(value.to_string());
                }
            }
        }
        // The saved place is the saver's baseline: an unchanged place is captured again as
        // nothing, so it is not rewritten on every run.
        if let Some(saved) = self.place_value.clone() {
            self.saver = mdshared_ui::window_state::Saver::new().with_saved(&saved);
        }
        self.place_path = path;
        self
    }

    // ---- widget sync --------------------------------------------------------------------------

    /// Rebuilds every widget from the edit config (after a revert or a selection change). Not
    /// called per frame.
    fn sync_all(&mut self) {
        self.sync_curves();
        self.sync_channels();
        if let Some(i) = self.cur_sensor
            && i >= self.edit.sensors.len()
        {
            self.cur_sensor = None;
        }
        if self.cur_sensor.is_none() && !self.edit.sensors.is_empty() {
            self.cur_sensor = Some(0);
        }
        self.sync_sensor_editor();
        self.mark_dirty();
    }

    /// The curve editor's widgets from `edit.profiles[cur_profile]`.
    fn sync_curves(&mut self) {
        if self.cur_profile >= self.edit.profiles.len() {
            self.cur_profile = 0;
        }
        let profiles = self
            .edit
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| (i, p.name.clone()))
            .collect::<Vec<_>>();
        self.profile_dd = Dropdown::new(profiles, self.cur_profile);
        // The profile's sensor: the built-ins first, then the custom sensors.
        let options = self.sensor_options();
        let selected = options
            .iter()
            .position(|(_, label)| *label == self.cur_profile_sensor())
            .unwrap_or(0);
        self.curve_sensor_dd = Dropdown::new(options, selected);
        let (kind, deviance, delay, smax, smaxdec, smin) = {
            let Some(profile) = self.edit.profiles.get(self.cur_profile) else {
                return;
            };
            let f = &profile.function;
            let (kind, deviance, delay) = match &f.kind {
                FunctionKind::Standard { deviance, response_delay, .. } => (
                    0u8,
                    f64::from(deviance.unwrap_or(2.0)),
                    f64::from(response_delay.unwrap_or(3)),
                ),
                FunctionKind::Identity => (1u8, 2.0, 3.0),
            };
            (
                kind,
                deviance,
                delay,
                f64::from(f.step_size_max),
                f64::from(f.step_size_max_decreasing),
                f64::from(f.step_size_min),
            )
        };
        self.ftype_dd.select(kind as usize);
        self.nf_deviance.set_value(deviance);
        self.nf_delay.set_value(delay);
        self.nf_smax.set_value(smax);
        self.nf_smaxdec.set_value(smaxdec);
        self.nf_smin.set_value(smin);
        self.sel_point = None;
        self.drag = None;
        self.hover_point = None;
    }

    fn cur_profile_sensor(&self) -> String {
        self.edit
            .profiles
            .get(self.cur_profile)
            .map(|p| p.sensor.clone())
            .unwrap_or_default()
    }

    /// `(index, label)` of every temperature source: the two built-ins, then the custom
    /// sensors in the config's order. The index maps through [`FanApp::sensor_option_value`].
    fn sensor_options(&self) -> Vec<(usize, String)> {
        let mut options = vec![(0usize, SOURCE_CPU_PACKAGE.to_string()), (1, SOURCE_GPU_CORE.to_string())];
        options[0].1 = "CPU package".to_string();
        options[1].1 = "GPU core".to_string();
        for (i, sensor) in self.edit.sensors.iter().enumerate() {
            options.push((2 + i, sensor.name.clone()));
        }
        options
    }

    fn sensor_option_value(&self, i: usize) -> String {
        match i {
            0 => SOURCE_CPU_PACKAGE.to_string(),
            1 => SOURCE_GPU_CORE.to_string(),
            n => self
                .edit
                .sensors
                .get(n - 2)
                .map(|s| s.name.clone())
                .unwrap_or_default(),
        }
    }

    /// The eight channel rows' widgets.
    fn sync_channels(&mut self) {
        for i in 0..8 {
            let index = i as u8;
            let (name, profile, min_duty) = match self.edit.channels.iter().find(|c| c.index == index) {
                Some(c) => (c.name.clone(), c.profile.clone(), f64::from(c.min_duty)),
                None => (format!("Channel {index}"), None, 0.0),
            };
            self.c_name[i].field_mut().set_text(&name);
            let mut options = vec![(0u8, "BIOS".to_string())];
            for (k, profile) in self.edit.profiles.iter().enumerate() {
                options.push(((k + 1) as u8, profile.name.clone()));
            }
            let selected = profile
                .as_deref()
                .and_then(|name| self.edit.profiles.iter().position(|p| p.name == name))
                .map_or(0, |k| k + 1);
            let mut dd = Dropdown::new(options, 0);
            dd.select(selected);
            self.c_profile[i] = dd;
            self.c_min[i].set_value(min_duty);
        }
    }

    /// The sensor editor's widgets from `edit.sensors[cur_sensor]`.
    fn sync_sensor_editor(&mut self) {
        let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get(i)) else {
            self.s_name.field_mut().set_text("");
            self.kind_dd.select(0);
            self.chips.clear();
            self.add_source_dd = Dropdown::new(Vec::<(usize, String)>::new(), 0);
            self.source_dd = Dropdown::new(self.sensor_options(), 0);
            return;
        };
        self.s_name.field_mut().set_text(&sensor.name);
        let mut window = 20.0f64;
        let mut mixfn = 3u8;
        let mut source_index = 0usize;
        let kind = match &sensor.kind {
            SensorKind::TimeAverage { source, time_window_seconds }
            | SensorKind::ExponentialMovingAvg { source, time_window_seconds } => {
                window = f64::from(*time_window_seconds);
                source_index = self
                    .sensor_options()
                    .iter()
                    .position(|(_, label)| *label == *source)
                    .unwrap_or(0);
                if matches!(sensor.kind, SensorKind::TimeAverage { .. }) {
                    0u8
                } else {
                    1u8
                }
            }
            SensorKind::Mix { mix_function, sources } => {
                mixfn = match mix_function {
                    MixFunction::Min => 0,
                    MixFunction::Max => 1,
                    MixFunction::Delta => 2,
                    MixFunction::Avg => 3,
                    MixFunction::Sum => 4,
                };
                self.chips = sources.iter().map(|s| Chip::new(s.clone()).removable()).collect();
                2u8
            }
        };
        self.kind_dd.select(kind as usize);
        self.mixfn_dd.select(mixfn as usize);
        self.nf_window.set_value(window);
        self.source_dd = Dropdown::new(self.sensor_options(), source_index);
        self.add_source_dd = Dropdown::new(self.addable_sources(), 0);
        if kind != 2 {
            self.chips.clear();
        }
    }

    /// Sources a new mix source may take: the built-ins and every sensor before the selected
    /// one (the config's own rule, so Apply can pass validation), less the ones already used.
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
        let mut out = vec![
            (0usize, "CPU package".to_string()),
            (1, "GPU core".to_string()),
        ];
        for (i, sensor) in self.edit.sensors.iter().take(cur).enumerate() {
            out.push((2 + i, sensor.name.clone()));
        }
        out.retain(|(_, label)| !existing.contains(label));
        out
    }

    fn cur_sensor_sensor(&self) -> Option<&CustomSensor> {
        self.cur_sensor.and_then(|i| self.edit.sensors.get(i))
    }

    /// Selects a sensor in the list and rebuilds its editor (committing the window field of
    /// the one that had it).
    pub fn select_sensor(&mut self, i: usize) {
        if self.cur_sensor.is_some() {
            self.apply_number_target(T::Window);
        }
        self.cur_sensor = Some(i);
        self.sync_sensor_editor();
    }

    /// The number field and field input a target names, for routing.
    fn number_pair_mut(&mut self, t: T) -> (&mut NumberField, &mut FieldInput) {
        match t {
            T::Deviance => (&mut self.nf_deviance, &mut self.in_deviance),
            T::Delay => (&mut self.nf_delay, &mut self.in_delay),
            T::StepMax => (&mut self.nf_smax, &mut self.in_smax),
            T::StepMaxDec => (&mut self.nf_smaxdec, &mut self.in_smaxdec),
            T::StepMin => (&mut self.nf_smin, &mut self.in_smin),
            T::Window => (&mut self.nf_window, &mut self.in_window),
            T::ChanMin(i) => (&mut self.c_min[i], &mut self.in_c_min[i]),
            _ => unreachable!("{t:?} is not a number target"),
        }
    }

    /// The number field a target names, for drawing.
    fn number_field_mut(&mut self, t: T) -> &mut NumberField {
        match t {
            T::Deviance => &mut self.nf_deviance,
            T::Delay => &mut self.nf_delay,
            T::StepMax => &mut self.nf_smax,
            T::StepMaxDec => &mut self.nf_smaxdec,
            T::StepMin => &mut self.nf_smin,
            T::Window => &mut self.nf_window,
            T::ChanMin(i) => &mut self.c_min[i],
            _ => unreachable!("{t:?} is not a number target"),
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = self.edit != self.saved;
    }

    // ---- focus ----------------------------------------------------------------------------------

    /// Puts the keyboard on `target`, committing a number field that loses it.
    fn set_focus(&mut self, cx: &mut Cx<'_, ()>, target: Option<T>) {
        let old = self.focus.focused();
        if old == target {
            return;
        }
        if let Some(old) = old
            && old.is_number()
        {
            self.apply_number_target(old);
        }
        self.wheel_rem = 0.0; // a fraction was for the field that just lost the keyboard
        match target {
            Some(t) => {
                self.focus.focus(t);
            }
            None => self.focus.blur(),
        }
        self.update_ime(cx);
    }

    fn update_ime(&mut self, cx: &mut Cx<'_, ()>) {
        let area = self.focus.focused().and_then(|t| self.text_surface_rect(t));
        cx.set_ime_focus(area);
    }

    /// The rectangle an input method composes into, for the focused text surface.
    fn text_surface_rect(&self, t: T) -> Option<Rect> {
        let layout = self.layout.as_ref()?;
        match t {
            T::SensorName => Some(layout.s_name),
            T::Deviance => Some(layout.deviance),
            T::Delay => Some(layout.delay),
            T::StepMax => Some(layout.smax),
            T::StepMaxDec => Some(layout.smaxdec),
            T::StepMin => Some(layout.smin),
            T::Window => Some(layout.s_window),
            T::ChanName(i) => layout.c_name.get(i).copied(),
            T::ChanMin(i) => layout.c_min.get(i).copied(),
            _ => None,
        }
    }

    /// Commits the number field `t` names and stores its value in the edit config.
    fn apply_number_target(&mut self, t: T) {
        let value = match t {
            T::Deviance => committed(&mut self.nf_deviance),
            T::Delay => committed(&mut self.nf_delay),
            T::StepMax => committed(&mut self.nf_smax),
            T::StepMaxDec => committed(&mut self.nf_smaxdec),
            T::StepMin => committed(&mut self.nf_smin),
            T::Window => committed(&mut self.nf_window),
            T::ChanMin(i) => committed(&mut self.c_min[i]),
            _ => None,
        };
        if let Some(v) = value {
            self.store_number(t, v);
        }
    }

    /// A committed number value into the edit config, by its target.
    fn store_number(&mut self, t: T, v: f64) {
        match t {
            T::Deviance | T::Delay => {
                if let Some(f) = self.edit.profiles.get_mut(self.cur_profile)
                    && let FunctionKind::Standard { deviance, response_delay, .. } = &mut f.function.kind
                {
                    if t == T::Deviance {
                        *deviance = Some(v as f32);
                    } else {
                        *response_delay = Some(v as u8);
                    }
                }
            }
            T::StepMax | T::StepMaxDec | T::StepMin => {
                if let Some(f) = self.edit.profiles.get_mut(self.cur_profile) {
                    match t {
                        T::StepMax => f.function.step_size_max = v as u8,
                        T::StepMaxDec => f.function.step_size_max_decreasing = v as u8,
                        _ => f.function.step_size_min = v as u8,
                    }
                }
            }
            T::Window => {
                if let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get_mut(i)) {
                    match &mut sensor.kind {
                        SensorKind::TimeAverage { time_window_seconds, .. }
                        | SensorKind::ExponentialMovingAvg { time_window_seconds, .. } => {
                            *time_window_seconds = v as u16;
                        }
                        SensorKind::Mix { .. } => {}
                    }
                }
            }
            T::ChanMin(i) => {
                let index = i as u8;
                if let Some(channel) = self.edit.channels.iter_mut().find(|c| c.index == index) {
                    channel.min_duty = v as u8;
                }
            }
            _ => {}
        }
        self.mark_dirty();
    }

    // ---- events ---------------------------------------------------------------------------------

    /// Lets go of every press the window holds, without acting (rule 2).
    fn let_go(&mut self) {
        self.drag = None;
        self.text_press = None;
        self.wheel_rem = 0.0;
        let mut holders: Vec<&mut dyn press::LetGo> = vec![&mut self.pressed];
        for chip in &mut self.chips {
            holders.push(chip);
        }
        // Every field input: an open edit menu or a held selection drag closes.
        for input in [
            &mut self.in_s_name,
            &mut self.in_deviance,
            &mut self.in_delay,
            &mut self.in_smax,
            &mut self.in_smaxdec,
            &mut self.in_smin,
            &mut self.in_window,
        ] {
            holders.push(input);
        }
        for input in &mut self.in_c_name {
            holders.push(input);
        }
        for input in &mut self.in_c_min {
            holders.push(input);
        }
        for nf in [
            &mut self.nf_deviance,
            &mut self.nf_delay,
            &mut self.nf_smax,
            &mut self.nf_smaxdec,
            &mut self.nf_smin,
            &mut self.nf_window,
        ] {
            holders.push(nf);
        }
        for nf in &mut self.c_min {
            holders.push(nf);
        }
        press::let_go_all(&mut holders);
        for dd in [
            &mut self.profile_dd,
            &mut self.curve_sensor_dd,
            &mut self.source_dd,
            &mut self.add_source_dd,
        ] {
            dd.cancel();
        }
        for dd in [&mut self.ftype_dd, &mut self.kind_dd, &mut self.mixfn_dd] {
            dd.cancel();
        }
        for dd in &mut self.c_profile {
            dd.cancel();
        }
    }

    /// Routes the events of the visible section's widgets. `true`: taken, stop. A lost press
    /// or keyboard reaches every section's dropdowns and field inputs first: an open list
    /// closes only when its own route sees `Focus(false)` (rule 2).
    fn route_widgets(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) -> bool {
        if press::is_lost(e) {
            self.route_lost(cx, layout, e);
        }
        match self.section {
            CURVES => self.route_curves(cx, layout, e),
            SENSORS => self.route_sensors(cx, layout, e),
            CHANNELS => self.route_channels(cx, layout, e),
            _ => false,
        }
    }

    /// The lost-press route: every dropdown and field input of every section, drawn or not.
    fn route_lost(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) {
        let scale = cx.scale();
        for (dd, r) in [
            (&mut self.profile_dd, layout.profile_dd),
            (&mut self.curve_sensor_dd, layout.sensor_dd),
            (&mut self.source_dd, layout.s_source),
            (&mut self.add_source_dd, layout.s_add_source),
        ] {
            dd.input_event(cx, r, false, e);
        }
        for (dd, r) in [
            (&mut self.ftype_dd, layout.ftype_dd),
            (&mut self.kind_dd, layout.s_kind),
            (&mut self.mixfn_dd, layout.s_mixfn),
        ] {
            dd.input_event(cx, r, false, e);
        }
        for (i, dd) in self.c_profile.iter_mut().enumerate() {
            dd.input_event(cx, layout.c_profile[i], false, e);
        }
        let area = self.s_name.input_area(layout.s_name, scale);
        self.in_s_name
            .on_event(cx, self.s_name.field_mut(), area, false, e);
        for i in 0..8 {
            let area = self.c_name[i].input_area(layout.c_name[i], scale);
            self.in_c_name[i]
                .on_event(cx, self.c_name[i].field_mut(), area, false, e);
        }
        for (t, r) in [
            (T::Deviance, layout.deviance),
            (T::Delay, layout.delay),
            (T::StepMax, layout.smax),
            (T::StepMaxDec, layout.smaxdec),
            (T::StepMin, layout.smin),
            (T::Window, layout.s_window),
        ] {
            let (nf, input) = self.number_pair_mut(t);
            let area = nf.input_area(r, scale);
            input.on_event(cx, nf.field_mut(), area, false, e);
        }
        for (i, r) in layout.c_min.iter().enumerate() {
            let (nf, input) = self.number_pair_mut(T::ChanMin(i));
            let area = nf.input_area(*r, scale);
            input.on_event(cx, nf.field_mut(), area, false, e);
        }
    }

    fn route_curves(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) -> bool {
        // The drop-downs first: an open list takes everything.
        for (t, r) in [
            (T::ProfileDd, layout.profile_dd),
            (T::CurveSensorDd, layout.sensor_dd),
            (T::FTypeDd, layout.ftype_dd),
        ] {
            let focused = self.focus.is_focused(t);
            let outcome = match t {
                T::ProfileDd => dropdown_event(cx, &mut self.profile_dd, r, focused, e),
                T::CurveSensorDd => dropdown_event(cx, &mut self.curve_sensor_dd, r, focused, e),
                _ => dropdown_event(cx, &mut self.ftype_dd, r, focused, e),
            };
            match outcome {
                dropdown::InputOutcome::Unused => {}
                dropdown::InputOutcome::Focus => self.set_focus(cx, Some(t)),
                dropdown::InputOutcome::Chosen(i) => {
                    self.set_focus(cx, Some(t));
                    self.on_curve_dropdown(t, i);
                    cx.request_redraw_all();
                    return true;
                }
                _ => return true, // Taken / Redraw
            }
        }
        // The function's number fields (the standard ones only while the type is standard).
        let standard = self.ftype_dd.selected_value() != Some(&1);
        for (t, r) in [
            (T::Deviance, layout.deviance),
            (T::Delay, layout.delay),
            (T::StepMax, layout.smax),
            (T::StepMaxDec, layout.smaxdec),
            (T::StepMin, layout.smin),
        ] {
            if !standard && (t == T::Deviance || t == T::Delay) {
                continue;
            }
            if let Some(v) = self.number_event(cx, t, r, e) {
                self.store_number(t, v);
                cx.request_redraw_all();
                return true;
            }
        }
        false
    }

    /// A choice in the curve editor: the profile, its sensor, or the function's type.
    fn on_curve_dropdown(&mut self, t: T, choice: usize) {
        match t {
            T::ProfileDd => {
                self.apply_function_fields(); // commit the old profile's fields first
                self.cur_profile = choice;
                self.sync_curves();
            }
            T::CurveSensorDd => {
                let value = self.sensor_option_value(choice);
                if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile) {
                    profile.sensor = value;
                }
            }
            T::FTypeDd => {
                if let Some(f) = self.edit.profiles.get_mut(self.cur_profile) {
                    f.function.kind = if choice == 0 {
                        FunctionKind::Standard {
                            deviance: Some(2.0),
                            deviance_decreasing: Some(4.0),
                            only_downward: Some(false),
                            response_delay: Some(3),
                            response_delay_decreasing: Some(8),
                        }
                    } else {
                        FunctionKind::Identity
                    };
                }
                self.sync_curves();
            }
            _ => {}
        }
        self.mark_dirty();
    }

    /// The function's number fields' committed values into the profile (a profile switch
    /// commits the old profile's fields first).
    fn apply_function_fields(&mut self) {
        if let Some(v) = committed(&mut self.nf_deviance) {
            self.store_number(T::Deviance, v);
        }
        if let Some(v) = committed(&mut self.nf_delay) {
            self.store_number(T::Delay, v);
        }
        if let Some(v) = committed(&mut self.nf_smax) {
            self.store_number(T::StepMax, v);
        }
        if let Some(v) = committed(&mut self.nf_smaxdec) {
            self.store_number(T::StepMaxDec, v);
        }
        if let Some(v) = committed(&mut self.nf_smin) {
            self.store_number(T::StepMin, v);
        }
    }

    fn route_sensors(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) -> bool {
        // Nothing is selected: the editor is not drawn, so none of it takes events.
        if self.cur_sensor.is_none() {
            return false;
        }
        let is_mix = self.kind_dd.selected_value() == Some(&2);
        // The drop-downs: the kind always; the mix rows or the single-source rows, never both.
        let dropdowns: [(T, Rect); 3] = if is_mix {
            [
                (T::KindDd, layout.s_kind),
                (T::MixFnDd, layout.s_mixfn),
                (T::AddSource, layout.s_add_source),
            ]
        } else {
            [
                (T::KindDd, layout.s_kind),
                (T::SourceDd, layout.s_source),
                (T::SourceDd, layout.s_source), // unused pad: the same row is not routed twice
            ]
        };
        let count = if is_mix { 3 } else { 2 };
        for &(t, r) in &dropdowns[..count] {
            if r.w <= 0.0 {
                continue;
            }
            let focused = self.focus.is_focused(t);
            let outcome = match t {
                T::KindDd => dropdown_event(cx, &mut self.kind_dd, r, focused, e),
                T::MixFnDd => dropdown_event(cx, &mut self.mixfn_dd, r, focused, e),
                T::SourceDd => dropdown_event(cx, &mut self.source_dd, r, focused, e),
                _ => dropdown_event(cx, &mut self.add_source_dd, r, focused, e),
            };
            match outcome {
                dropdown::InputOutcome::Unused => {}
                dropdown::InputOutcome::Focus => self.set_focus(cx, Some(t)),
                dropdown::InputOutcome::Chosen(k) => {
                    self.set_focus(cx, Some(t));
                    self.on_sensor_dropdown(t, k);
                    cx.request_redraw_all();
                    return true;
                }
                _ => return true,
            }
        }
        // The window field only while it is drawn (a mix sensor shows chips in its place).
        if !is_mix
            && let Some(v) = self.number_event(cx, T::Window, layout.s_window, e)
        {
            self.store_number(T::Window, v);
            cx.request_redraw_all();
            return true;
        }
        let focused = self.focus.is_focused(T::SensorName);
        let outcome = self.s_name.on_event(cx, &mut self.in_s_name, layout.s_name, focused, e);
        if outcome == FieldOutcome::Focus {
            self.set_focus(cx, Some(T::SensorName));
            return true;
        }
        if outcome.taken() {
            return true;
        }
        if outcome == FieldOutcome::Edited
            && let Some(sensor) = self.cur_sensor.and_then(|i| self.edit.sensors.get_mut(i))
        {
            sensor.name = self.s_name.text().to_string();
            self.mark_dirty();
            cx.request_redraw_all();
        }
        // The mix sources' chips.
        if let Event::Press { x, y, button: MouseButton::Left, .. } = e {
            for (i, r) in layout.s_chips.iter().enumerate() {
                if let Some(chip) = self.chips.get_mut(i)
                    && chip.press(*r, *x, *y)
                {
                    return true;
                }
            }
        }
        if let Event::Release { x, y, button: MouseButton::Left, .. } = e {
            for (i, r) in layout.s_chips.iter().enumerate() {
                if let Some(chip) = self.chips.get_mut(i)
                    && chip.release(*r, *x, *y)
                {
                    self.remove_mix_source(i);
                    cx.request_redraw_all();
                    return true;
                }
            }
        }
        false
    }

    fn on_sensor_dropdown(&mut self, t: T, choice: usize) {
        let Some(index) = self.cur_sensor else {
            return;
        };
        // The choices' values, computed before the config is borrowed for editing.
        let source_value = self.sensor_option_value(choice);
        let add_label = self
            .addable_sources()
            .into_iter()
            .find(|(v, _)| *v == choice)
            .map(|(_, label)| label);
        let Some(sensor) = self.edit.sensors.get_mut(index) else {
            return;
        };
        match t {
            T::KindDd => {
                let (source, window) = match &sensor.kind {
                    SensorKind::TimeAverage { source, time_window_seconds }
                    | SensorKind::ExponentialMovingAvg { source, time_window_seconds } => {
                        (source.clone(), *time_window_seconds)
                    }
                    SensorKind::Mix { sources, .. } => (
                        sources.first().cloned().unwrap_or_else(|| SOURCE_CPU_PACKAGE.to_string()),
                        20,
                    ),
                };
                sensor.kind = match choice {
                    0 => SensorKind::TimeAverage { source, time_window_seconds: window },
                    1 => SensorKind::ExponentialMovingAvg { source, time_window_seconds: window },
                    _ => SensorKind::Mix {
                        mix_function: MixFunction::Avg,
                        sources: vec![source],
                    },
                };
            }
            T::MixFnDd => {
                if let SensorKind::Mix { mix_function, .. } = &mut sensor.kind {
                    *mix_function = match choice {
                        0 => MixFunction::Min,
                        1 => MixFunction::Max,
                        2 => MixFunction::Delta,
                        3 => MixFunction::Avg,
                        _ => MixFunction::Sum,
                    };
                }
            }
            T::SourceDd => {
                match &mut sensor.kind {
                    SensorKind::TimeAverage { source, .. }
                    | SensorKind::ExponentialMovingAvg { source, .. } => *source = source_value,
                    SensorKind::Mix { .. } => {}
                }
            }
            T::AddSource => {
                if let Some(label) = add_label
                    && let SensorKind::Mix { sources, .. } = &mut sensor.kind
                    && !sources.contains(&label)
                {
                    sources.push(label);
                }
            }
            _ => {}
        }
        self.sync_sensor_editor();
        self.mark_dirty();
    }
    fn remove_mix_source(&mut self, chip_index: usize) {
        let Some(index) = self.cur_sensor else {
            return;
        };
        let Some(sensor) = self.edit.sensors.get_mut(index) else {
            return;
        };
        if let SensorKind::Mix { sources, .. } = &mut sensor.kind
            && chip_index < sources.len()
        {
            sources.remove(chip_index);
            self.sync_sensor_editor();
            self.mark_dirty();
        }
    }

    fn route_channels(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) -> bool {
        for i in 0..8 {
            let t = T::ChanProfile(i);
            let focused = self.focus.is_focused(t);
            let outcome = dropdown_event(cx, &mut self.c_profile[i], layout.c_profile[i], focused, e);
            match outcome {
                dropdown::InputOutcome::Unused => {}
                dropdown::InputOutcome::Focus => self.set_focus(cx, Some(t)),
                dropdown::InputOutcome::Chosen(k) => {
                    self.set_focus(cx, Some(t));
                    let index = i as u8;
                    if let Some(channel) = self.edit.channels.iter_mut().find(|c| c.index == index) {
                        channel.profile = if k == 0 {
                            None
                        } else {
                            self.edit.profiles.get(k - 1).map(|p| p.name.clone())
                        };
                        self.mark_dirty();
                        cx.request_redraw_all();
                    }
                    return true;
                }
                _ => return true,
            }
            if let Some(v) = self.number_event(cx, T::ChanMin(i), layout.c_min[i], e) {
                self.store_number(T::ChanMin(i), v);
                cx.request_redraw_all();
                return true;
            }
            let t = T::ChanName(i);
            let focused = self.focus.is_focused(t);
            let outcome = self.c_name[i].on_event(cx, &mut self.in_c_name[i], layout.c_name[i], focused, e);
            if outcome == FieldOutcome::Focus {
                self.set_focus(cx, Some(t));
                return true;
            }
            if outcome.taken() {
                return true;
            }
            if outcome == FieldOutcome::Edited {
                let index = i as u8;
                if let Some(channel) = self.edit.channels.iter_mut().find(|c| c.index == index) {
                    channel.name = self.c_name[i].text().to_string();
                    self.mark_dirty();
                    cx.request_redraw_all();
                }
            }
        }
        false
    }

    /// One number field's whole event route. `Some(v)`: the value committed to `v`.
    fn number_event(&mut self, cx: &mut Cx<'_, ()>, t: T, r: Rect, e: &Event) -> Option<f64> {
        let scale = cx.scale();
        let focused = self.focus.is_focused(t);
        // The host's wheel delta is notches × WHEEL_LINE, a touchpad's fractions included:
        // split whole notches off, keeping the fraction for the next turn.
        let wheel_notches = if let Event::Wheel { dy, .. } = e {
            let notches = logic::wheel_notches(*dy, self.wheel_rem);
            self.wheel_rem = notches.1;
            Some(notches.0)
        } else {
            None
        };
        // Whether this field's text part holds the press (its release ends the selection
        // drag), read before the field is borrowed.
        let was_text = self.text_press == Some(t);
        // What the widget asked for; the app acts after the widgets' borrows end.
        enum Act {
            None,
            /// A committed value.
            Value(f64),
            /// Draw the field again.
            Redraw,
            /// The text part was pressed: give the field the keyboard.
            Focus,
            /// The release ended a text drag.
            TextEnd,
        }
        let act = {
            let (nf, input) = self.number_pair_mut(t);
            // An open edit menu takes the event before anything else; a press elsewhere
            // closes it and goes no further, so the click is not swallowed twice.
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
                            let outcome = input.on_event(cx, nf.field_mut(), area, true, e);
                            if outcome == FieldOutcome::Focus {
                                Act::Focus
                            } else {
                                Act::None
                            }
                        }
                        _ if hit != number::Hit::Outside => Act::Redraw,
                        _ => Act::None,
                    }
                }
                Event::Press { button: MouseButton::Right, .. } if focused => {
                    let area = nf.input_area(r, scale);
                    input.on_event(cx, nf.field_mut(), area, true, e);
                    Act::None
                }
                Event::MenuKey { .. } if focused => {
                    // The keyboard's context-menu key opens the same edit menu as the right
                    // click (rule 4).
                    let area = nf.input_area(r, scale);
                    input.on_event(cx, nf.field_mut(), area, true, e);
                    Act::None
                }
                Event::Release { button: MouseButton::Left, .. } => {
                    let released = nf.release();
                    if was_text {
                        let area = nf.input_area(r, scale);
                        let outcome = input.on_event(cx, nf.field_mut(), area, true, e);
                        if outcome.taken() || released {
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

    /// The graph: press and drag, double click adds, right click or Delete removes.
    fn graph_event(&mut self, cx: &mut Cx<'_, ()>, layout: &Layout, e: &Event) -> bool {
        let Some(profile) = self.edit.profiles.get(self.cur_profile) else {
            return false;
        };
        let points = profile.speed_profile.clone();
        let plot = layout.plot;
        match e {
            Event::Press { x, y, button: MouseButton::Left, clicks, .. } if plot.contains(*x, *y) => {
                self.set_focus(cx, Some(T::Graph));
                self.focus.pointer_used();
                let hit = logic::point_at(&points, plot, *x, *y);
                self.sel_point = hit;
                if hit.is_none() && *clicks == 2 {
                    if let Some((index, point)) = logic::insert_point(
                        &points,
                        logic::temp_of_x(*x, plot),
                        logic::duty_of_y(*y, plot),
                    ) {
                        self.edit.profiles[self.cur_profile].speed_profile.insert(index, point);
                        self.sel_point = Some(index);
                        self.mark_dirty();
                    }
                } else {
                    self.drag = hit;
                }
                cx.request_redraw(layout.graph);
                true
            }
            Event::Press { x, y, button: MouseButton::Right, .. } => {
                if let Some(i) = logic::point_at(&points, plot, *x, *y) {
                    self.remove_point(i);
                    cx.request_redraw(layout.graph);
                    true
                } else {
                    false
                }
            }
            Event::PointerMove { x, y } => {
                let over = logic::point_at(&points, plot, *x, *y);
                // The cursor changes only when it differs from the one last asked for: over a
                // point the hand, anywhere else the arrow (finding 13).
                let want = if over.is_some() {
                    mdshared_ui::cursor::Cursor::Hand
                } else {
                    mdshared_ui::cursor::Cursor::Default
                };
                if want != self.last_cursor {
                    cx.set_cursor(want);
                    self.last_cursor = want;
                }
                if let Some(i) = self.drag {
                    let (temp, duty) = logic::drag_point(
                        &points,
                        i,
                        logic::temp_of_x(*x, plot),
                        logic::duty_of_y(*y, plot),
                    );
                    if let Some(profile) = self.edit.profiles.get_mut(self.cur_profile)
                        && profile.speed_profile.get(i) != Some(&(temp, duty))
                    {
                        profile.speed_profile[i] = (temp, duty);
                        self.mark_dirty();
                    }
                    cx.request_redraw(layout.graph);
                    true
                } else {
                    if self.hover_point != over {
                        self.hover_point = over;
                        cx.request_redraw(layout.graph);
                    }
                    false
                }
            }
            Event::Release { button: MouseButton::Left, .. } => {
                if self.drag.take().is_some() {
                    cx.request_redraw(layout.graph);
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
                if let Some(i) = self.sel_point {
                    self.remove_point(i);
                    cx.request_redraw(layout.graph);
                }
                true
            }
            Event::MenuKey { .. } if self.focus.is_focused(T::Graph) => {
                // The context-menu key with a selected point: the same as its right click.
                if let Some(i) = self.sel_point {
                    self.remove_point(i);
                    cx.request_redraw(layout.graph);
                }
                true
            }
            _ => false,
        }
    }

    fn remove_point(&mut self, i: usize) {
        let Some(profile) = self.edit.profiles.get(self.cur_profile) else {
            return;
        };
        if let Some(points) = logic::remove_point(&profile.speed_profile, i) {
            self.edit.profiles[self.cur_profile].speed_profile = points;
            self.sel_point = None;
            self.mark_dirty();
        }
    }

    // ---- hit testing ----------------------------------------------------------------------------

    /// The plain pointer targets: the caption buttons, the segment bar, the sensor list and
    /// the footer buttons. (The drop-downs, the fields, the chips and the graph route
    /// themselves.)
    fn plain_target(&self, layout: &Layout, x: f32, y: f32) -> Option<T> {
        let w = layout.win_w;
        if !chrome::NATIVE_FRAME {
            for (n, cap) in [Cap::Close, Cap::Max, Cap::Min].into_iter().enumerate() {
                if chrome::win_button_rect(w, n).contains(x, y) {
                    return Some(T::Caption(cap));
                }
            }
        }
        if let Some(i) = segments::selector_at(&layout.segs, x, y) {
            return Some(T::Seg(i));
        }
        for (i, r) in layout.sensor_rows.iter().enumerate() {
            if r.contains(x, y) {
                return Some(T::SensorRow(i));
            }
        }
        for (t, r) in [
            (T::AddSensor, layout.add_sensor),
            (T::RemoveSensor, layout.remove_sensor),
            (T::Apply, layout.apply),
            (T::Revert, layout.revert),
        ] {
            if r.contains(x, y) {
                return Some(t);
            }
        }
        None
    }

    // ---- apply / revert -------------------------------------------------------------------------

    fn do_apply(&mut self, cx: &mut Cx<'_, ()>) {
        if !logic::apply_enabled(self.dirty) {
            return; // inert while disabled: a greyed Apply never writes (finding 2)
        }
        match self.edit.validate() {
            Ok(()) => {
                let result = config_path()
                    .ok_or_else(|| std::io::Error::other("no %APPDATA% directory"))
                    .and_then(|path| {
                        // The first save over a file that did not load keeps the original
                        // beside it: it did not parse, but it is the user's hand at work.
                        if self.load_error.is_some() && path.exists() {
                            let backup =
                                path.with_extension(format!("toml.bad-{}", logic::unix_now_ms() / 1000));
                            let _ = std::fs::copy(&path, &backup);
                        }
                        save_atomic(&path, &self.edit)
                    });
                match result {
                    Ok(()) => {
                        self.saved = self.edit.clone();
                        self.dirty = false;
                        self.errors.clear();
                        self.fresh = false;
                        self.load_error = None;
                    }
                    Err(e) => self.errors = vec![format!("saving failed: {e}")],
                }
            }
            Err(errors) => self.errors = errors,
        }
        cx.request_redraw_all();
    }

    fn do_revert(&mut self, cx: &mut Cx<'_, ()>) {
        self.edit = self.saved.clone();
        self.errors.clear();
        self.cur_sensor = self
            .cur_sensor
            .min(self.edit.sensors.len().checked_sub(1));
        self.sync_all();
        cx.request_redraw_all();
    }

    fn activate(&mut self, cx: &mut Cx<'_, ()>, t: T) {
        match t {
            T::Apply => self.do_apply(cx),
            T::Revert => self.do_revert(cx),
            T::Caption(Cap::Close) => self.close_window(cx),
            T::Caption(Cap::Max) => cx.toggle_maximize(),
            T::Caption(Cap::Min) => cx.minimize(),
            T::AddSensor => {
                let n = self.edit.sensors.len() + 1;
                self.edit.sensors.push(CustomSensor {
                    name: format!("Sensor {n}"),
                    kind: SensorKind::TimeAverage {
                        source: SOURCE_CPU_PACKAGE.to_string(),
                        time_window_seconds: 20,
                    },
                });
                self.cur_sensor = Some(self.edit.sensors.len() - 1);
                self.sync_all();
                cx.request_redraw_all();
            }
            T::RemoveSensor => {
                if let Some(i) = self.cur_sensor
                    && i < self.edit.sensors.len()
                {
                    self.edit.sensors.remove(i);
                    self.cur_sensor = if self.edit.sensors.is_empty() {
                        None
                    } else {
                        Some(i.min(self.edit.sensors.len() - 1))
                    };
                    self.sync_all();
                    cx.request_redraw_all();
                }
            }
            T::SensorRow(i) => {
                if self.cur_sensor != Some(i) {
                    self.select_sensor(i); // commits the previous editor's window field first
                    cx.request_redraw_all();
                }
            }
            T::Seg(i) if self.section != i => {
                self.apply_number_target_of_section();
                self.section = i;
                cx.request_redraw_all();
            }
            T::Seg(_) => {}
            _ => {}
        }
    }

    /// Committing the number fields of the section being left.
    fn apply_number_target_of_section(&mut self) {
        match self.section {
            CURVES => self.apply_function_fields(),
            SENSORS => self.apply_number_target(T::Window),
            CHANNELS => {
                for i in 0..8 {
                    self.apply_number_target(T::ChanMin(i));
                }
            }
            _ => {}
        }
    }

    // ---- the 1 s tick ---------------------------------------------------------------------------

    fn arm_tick(&mut self, cx: &mut Cx<'_, ()>) {
        self.tick_armed = true;
        cx.timer_at("tick", cx.now() + Duration::from_secs(1));
    }

    fn on_tick(&mut self, cx: &mut Cx<'_, ()>, layout: Option<&Layout>) {
        let new = self.source.poll();
        let old = self.status;
        self.status = new;
        let Some(layout) = layout else {
            cx.request_redraw_all();
            return;
        };
        let now_unix = logic::unix_now_ms();
        let temps_changed = sensor_values_changed(old.as_ref(), new.as_ref());
        // Only the Overview's cells and the Curves graph show live values; nothing else is
        // asked for on a tick.
        if self.section == OVERVIEW {
            if logic::engine_changed(old.as_ref(), new.as_ref(), now_unix) {
                cx.request_redraw(layout.engine);
            }
            if temps_changed
                && let Some(rect) = union(&layout.temp_rows)
            {
                cx.request_redraw(rect);
            }
            for i in 0..8 {
                if channel_changed(old.as_ref(), new.as_ref(), i) {
                    let row = layout.chan_rows[i];
                    let cells = Rect::new(layout.values_x, row.y, row.right() - layout.values_x, row.h);
                    cx.request_redraw(cells);
                }
            }
        }
        // The graph's markers follow the profile sensor and the applied duty.
        if self.section == CURVES {
            let marker_changed = temps_changed
                || channel_marker_changed(old.as_ref(), new.as_ref(), self.marker_channel());
            if marker_changed {
                cx.request_redraw(layout.graph);
            }
        }
    }

    /// The first channel the selected profile drives (its applied duty marks the graph).
    fn marker_channel(&self) -> Option<usize> {
        let name = self.edit.profiles.get(self.cur_profile)?.name.clone();
        self.edit
            .channels
            .iter()
            .find(|c| c.profile.as_deref() == Some(name.as_str()))
            .map(|c| c.index as usize)
    }

    // ---- the frame ------------------------------------------------------------------------------

    /// Paints a whole frame from the models. The host cuts it to the damage. No `Cx`: the
    /// screenshot test calls this on a bare painter; `App::draw` wraps it with the caret
    /// blink, the animator and the snap-layouts button.
    pub fn draw_all(&mut self, p: &mut Painter, w: f32, h: f32, caret_on: bool, window_focused: bool) {
        let temp_count = self.status.as_ref().map_or(2, |s| 2 + s.sensor_count as usize);
        let sensor_count = self.edit.sensors.len();
        let chip_labels = self.mix_chip_labels();
        let layout = Layout::compute(p, w, h, temp_count, sensor_count, &chip_labels);

        self.focus.begin_frame();
        for i in 0..SECTIONS.len() {
            self.focus.add(T::Seg(i));
        }
        // Apply is a stop only while it can fire: disabled, it takes no keys (finding 2).
        if self.dirty {
            self.focus.add(T::Apply);
        }
        self.focus.add(T::Revert);
        match self.section {
            CURVES => {
                for t in [
                    T::ProfileDd,
                    T::Graph,
                    T::CurveSensorDd,
                    T::FTypeDd,
                    T::Deviance,
                    T::Delay,
                    T::StepMax,
                    T::StepMaxDec,
                    T::StepMin,
                ] {
                    self.focus.add(t);
                }
            }
            SENSORS => {
                for i in 0..sensor_count {
                    self.focus.add(T::SensorRow(i));
                }
                self.focus.add(T::AddSensor);
                if self.cur_sensor.is_some() {
                    self.focus.add(T::RemoveSensor);
                    self.focus.add(T::SensorName);
                    self.focus.add(T::KindDd);
                    let is_mix = self.kind_dd.selected_value() == Some(&2);
                    if is_mix {
                        self.focus.add(T::MixFnDd);
                        if !self.chips.is_empty() {
                            self.focus.add(T::AddSource);
                        }
                    } else {
                        self.focus.add(T::SourceDd);
                        self.focus.add(T::Window);
                    }
                }
            }
            CHANNELS => {
                for i in 0..8 {
                    self.focus.add(T::ChanName(i));
                    self.focus.add(T::ChanProfile(i));
                    self.focus.add(T::ChanMin(i));
                }
            }
            _ => {}
        }

        p.fill(Rect::new(0.0, 0.0, w, h), self.pal.page);
        self.draw_chrome(p, w, window_focused);
        self.draw_segments(p, &layout);
        match self.section {
            OVERVIEW => self.draw_overview(p, &layout),
            CURVES => self.draw_curves(p, &layout, caret_on, window_focused),
            SENSORS => self.draw_sensors(p, &layout, caret_on, window_focused),
            CHANNELS => self.draw_channels(p, &layout, caret_on, window_focused),
            _ => {}
        }
        self.draw_footer(p, &layout, window_focused);
        // The text fields' edit menus, over everything, last (rule 3): they are drawn from the
        // field inputs' own bookkeeping, and every one that is open must be on screen, or it
        // swallows the next click invisibly.
        let page = Rect::new(0.0, 0.0, w, h);
        self.in_s_name.draw_menu(p, &self.pal, page);
        for i in 0..8 {
            self.in_c_name[i].draw_menu(p, &self.pal, page);
        }
        for input in [
            &mut self.in_deviance,
            &mut self.in_delay,
            &mut self.in_smax,
            &mut self.in_smaxdec,
            &mut self.in_smin,
            &mut self.in_window,
        ] {
            input.draw_menu(p, &self.pal, page);
        }
        for input in &mut self.in_c_min {
            input.draw_menu(p, &self.pal, page);
        }
        self.focus.end_frame();
        self.layout = Some(layout);
    }

    /// The selected mix sensor's sources, as chip labels (the layout measures them).
    fn mix_chip_labels(&self) -> Vec<String> {
        self.cur_sensor_sensor()
            .and_then(|s| match &s.kind {
                SensorKind::Mix { sources, .. } => Some(sources.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn draw_chrome(&mut self, p: &mut Painter, w: f32, window_focused: bool) {
        let pal = self.pal;
        let title = Rect::new(0.0, 0.0, w, chrome::TITLE_H);
        p.fill(title, pal.title);
        let ink = if window_focused { pal.text } else { pal.muted };
        let mut label = String::new();
        if let Some(profile) = self.edit.profiles.get(self.cur_profile)
            && self.section == CURVES
        {
            label = format!(" \u{2014} {}", profile.name);
        }
        p.text(Face::Semibold, 13.0, PAD, title.cy(), &format!("{}{}", "fanctl", label), ink, w - PAD - 150.0);
        if !chrome::NATIVE_FRAME {
            for (n, b) in [Cap::Close, Cap::Max, Cap::Min].into_iter().enumerate() {
                let r = chrome::win_button_rect(w, n);
                let hover = self.pointer.is_some_and(|(x, y)| r.contains(x, y));
                chrome::draw_win_button(p, &pal, b.into(), r, false, hover, hover && self.pressed.is(&T::Caption(b)));
            }
        }
    }

    fn draw_segments(&mut self, p: &mut Painter, layout: &Layout) {
        let pal = self.pal;
        let rects = segments::draw_selector(
            p,
            &pal,
            layout.bar,
            &SECTIONS,
            Some(self.section),
            self.hover_seg,
        );
        debug_assert!(rects.len() == layout.segs.len());
    }

    fn draw_overview(&mut self, p: &mut Painter, layout: &Layout) {
        let pal = self.pal;
        let status = self.status;
        let now_unix = logic::unix_now_ms();
        // The engine line.
        let line = logic::engine_line(status.as_ref(), now_unix);
        let bad = line == "engine not running" || line.starts_with("config error") || line == "failed";
        p.text(
            Face::Semibold,
            13.0,
            layout.engine.x,
            layout.engine.cy(),
            &format!("Engine: {line}"),
            if bad { pal.danger } else { pal.text },
            layout.engine.w,
        );
        let Some(status) = status else {
            let row = layout.temp_rows.first().copied().unwrap_or(layout.engine);
            p.text(
                Face::Ui,
                12.5,
                PAD,
                row.cy(),
                "no status: the engine has not published a status block",
                pal.muted,
                layout.win_w - 2.0 * PAD,
            );
            return;
        };
        // The temperatures.
        let temp_value_r = layout.col_name + 300.0;
        for (i, (name, value)) in logic::sensor_lines(&status).into_iter().enumerate() {
            let Some(row) = layout.temp_rows.get(i) else { break };
            p.text(Face::Ui, 12.5, layout.col_name, row.cy(), &name, pal.text, temp_value_r - layout.col_name - 12.0);
            p.text_right(Face::Mono, 12.5, temp_value_r, row.cy(), &value, pal.text);
        }
        // The channel table's header.
        for (label, x, right) in [
            ("Name", layout.col_name, false),
            ("Profile", layout.col_profile, false),
            ("Target", layout.col_target_r, true),
            ("Applied", layout.col_applied_r, true),
            ("PWM", layout.col_pwm_r, true),
            ("RPM", layout.col_rpm_r, true),
            ("Mode", layout.col_mode_r, true),
        ] {
            if right {
                p.text_right(Face::Semibold, 11.0, x, layout.chan_head.cy(), label, pal.muted);
            } else {
                p.text(Face::Semibold, 11.0, x, layout.chan_head.cy(), label, pal.muted, 150.0);
            }
        }
        // The rows.
        for (i, row) in logic::channel_rows(&self.edit, &status).into_iter().enumerate() {
            let r = layout.chan_rows[i];
            if i % 2 == 1 {
                p.fill(r, mix(pal.page, pal.pane, 0.5));
            }
            p.text(Face::Ui, 12.5, layout.col_name, r.cy(), &row.name, pal.text, layout.col_profile - layout.col_name - 8.0);
            p.text(Face::Ui, 12.5, layout.col_profile, r.cy(), &row.profile, pal.muted, layout.values_x - layout.col_profile - 8.0);
            p.text_right(Face::Mono, 12.5, layout.col_target_r, r.cy(), &row.target, pal.text);
            p.text_right(Face::Mono, 12.5, layout.col_applied_r, r.cy(), &row.applied, pal.text);
            p.text_right(Face::Mono, 12.5, layout.col_pwm_r, r.cy(), &row.pwm, pal.text);
            p.text_right(
                Face::Mono,
                12.5,
                layout.col_rpm_r,
                r.cy(),
                &row.rpm,
                if row.rpm == "no tach" { pal.muted } else { pal.text },
            );
            p.text_right(
                Face::Ui,
                12.5,
                layout.col_mode_r,
                r.cy(),
                &row.mode,
                if row.mode == "manual" { pal.text } else { pal.muted },
            );
        }
    }

    fn draw_curves(&mut self, p: &mut Painter, layout: &Layout, caret_on: bool, window_focused: bool) {
        let pal = self.pal;
        let pointer = self.pointer;
        let hovered = |r: Rect| pointer.is_some_and(|(x, y)| r.contains(x, y));
        // The labels.
        for (label, r) in [
            ("Profile", layout.profile_dd),
            ("Sensor", layout.sensor_dd),
            ("Function", layout.ftype_dd),
        ] {
            p.text(Face::Ui, 12.0, r.x - 70.0, r.cy(), label, pal.muted, 64.0);
        }
        let standard = self.ftype_dd.selected_value() != Some(&1);
        for (label, r, shown) in [
            ("Deviance \u{b0}C", layout.deviance, standard),
            ("Delay s", layout.delay, standard),
            ("Step max", layout.smax, true),
            ("Step max \u{2193}", layout.smaxdec, true),
            ("Step min", layout.smin, true),
        ] {
            if shown {
                p.text(Face::Ui, 11.0, r.x, r.y - 8.0, label, pal.muted, 150.0);
            }
        }
        // The widgets, with their looks read before the fields are borrowed. A number field's
        // focused look is `is_focused` (a click puts the keyboard on it); the drop-downs keep
        // the keyboard-use ring.
        let hc = self.high_contrast;
        let look = |r: Rect, t: T, disabled: bool| DropdownLook {
            hovered: hovered(r),
            focused: self.focus.ring_visible(t) && window_focused,
            disabled,
        };
        dropdown::draw_dropdown(
            p,
            &pal,
            layout.profile_dd,
            &self.profile_dd,
            look(layout.profile_dd, T::ProfileDd, false),
        );
        dropdown::draw_dropdown(
            p,
            &pal,
            layout.sensor_dd,
            &self.curve_sensor_dd,
            look(layout.sensor_dd, T::CurveSensorDd, false),
        );
        dropdown::draw_dropdown(
            p,
            &pal,
            layout.ftype_dd,
            &self.ftype_dd,
            look(layout.ftype_dd, T::FTypeDd, false),
        );
        for (t, r, enabled) in [
            (T::Deviance, layout.deviance, standard),
            (T::Delay, layout.delay, standard),
            (T::StepMax, layout.smax, true),
            (T::StepMaxDec, layout.smaxdec, true),
            (T::StepMin, layout.smin, true),
        ] {
            let focused = self.focus.is_focused(t) && window_focused;
            let nlook = number::Look {
                focused,
                disabled: !enabled,
                hovered: hover_number(r, pointer),
                high_contrast: hc,
            };
            let nf = self.number_field_mut(t);
            number::draw(p, &pal, r, nf, nlook, caret_on && focused);
        }
        self.draw_graph(p, &layout.plot);
        // The open drop-down menus, over everything.
        let page = Rect::new(0.0, 0.0, layout.win_w, layout.win_h);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.profile_dd, page);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.curve_sensor_dd, page);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.ftype_dd, page);
    }

    /// The graph: axes, grid, the curve, its points, and the live markers.
    fn draw_graph(&mut self, p: &mut Painter, plot: &Rect) {
        let pal = self.pal;
        let Some(profile) = self.edit.profiles.get(self.cur_profile) else {
            return;
        };
        let points = profile.speed_profile.clone();
        let sensor_name = profile.sensor.clone();
        let grid = mix(pal.line, pal.page, 0.45);
        p.frame(*plot, 4.0, pal.pane, pal.line);
        let clip = p.clip(*plot);
        for temp in (30..100).step_by(10) {
            let x = logic::x_of_temp(temp as f32, *plot);
            p.fill(Rect::new(x, plot.y, p.px(), plot.h), grid);
        }
        for duty in (20..100).step_by(20) {
            let y = logic::y_of_duty(duty as u8, *plot);
            p.fill(Rect::new(plot.x, y, plot.w, p.px()), grid);
        }
        // The curve.
        if !points.is_empty() {
            let mut path = mdshared_ui::gfx::Path::new();
            for (i, (t, d)) in points.iter().enumerate() {
                let (x, y) = (logic::x_of_temp(*t, *plot), logic::y_of_duty(*d, *plot));
                path = if i == 0 { path.move_to(x, y) } else { path.line_to(x, y) };
            }
            p.stroke_path(&path, 2.0, pal.accent, 1.0);
        }
        // The live markers: the profile sensor's temperature and the applied duty. Skipped
        // when the engine is not running or does not report the value.
        let now_unix = logic::unix_now_ms();
        let status = self.status.filter(|s| logic::engine_line(Some(s), now_unix) != "engine not running");
        if let Some(status) = status {
            let temp = logic::sensor_value(&status, &sensor_name);
            if !temp.is_nan() {
                let x = logic::x_of_temp(temp, *plot);
                p.fill(Rect::new(x, plot.y, p.px(), plot.h), pal.warn);
                let label = format!("{sensor_name} {temp:.1} \u{b0}C");
                p.text(
                    Face::Mono,
                    11.0,
                    (x + 6.0).min(plot.right() - 130.0),
                    plot.y + 10.0,
                    &label,
                    pal.warn,
                    124.0,
                );
            }
            if let Some(channel) = self.marker_channel() {
                let applied = status.channels[channel].applied_duty;
                if !applied.is_nan() {
                    let y = logic::y_of_duty(applied.clamp(0.0, 100.0) as u8, *plot);
                    p.fill(Rect::new(plot.x, y, plot.w, p.px()), pal.warn);
                    p.text_right(
                        Face::Mono,
                        11.0,
                        plot.right() - 4.0,
                        y - 9.0,
                        &format!("applied {applied:.0} %"),
                        pal.warn,
                    );
                }
            }
        }
        // The points, over the curve and the markers.
        for (i, (t, d)) in points.iter().enumerate() {
            let (x, y) = (logic::x_of_temp(*t, *plot), logic::y_of_duty(*d, *plot));
            let selected = self.sel_point == Some(i) || self.drag == Some(i);
            let size = if selected || self.hover_point == Some(i) { 9.0 } else { 7.0 };
            let r = Rect::new(x - size / 2.0, y - size / 2.0, size, size);
            if selected {
                p.rbox(r, size / 2.0, pal.accent);
            } else {
                p.rbox(r, size / 2.0, pal.popup);
                p.frame(r, size / 2.0, pal.popup, pal.accent);
            }
        }
        p.restore(clip);
        // The axes' numbers.
        for temp in (20..=110).step_by(15) {
            let x = logic::x_of_temp(temp as f32, *plot);
            p.text_center(
                Face::Mono,
                10.5,
                Rect::new(x - 20.0, plot.bottom() + 4.0, 40.0, 14.0),
                &temp.to_string(),
                pal.muted,
            );
        }
        for duty in (0..=100).step_by(25) {
            let y = logic::y_of_duty(duty as u8, *plot);
            p.text_right(Face::Mono, 10.5, plot.x - 6.0, y, &duty.to_string(), pal.muted);
        }
    }

    fn draw_sensors(&mut self, p: &mut Painter, layout: &Layout, caret_on: bool, window_focused: bool) {
        let pal = self.pal;
        let hc = self.high_contrast;
        let pointer = self.pointer;
        let ring = |t: T| self.focus.ring_visible(t) && window_focused;
        let hovered = |r: Rect| pointer.is_some_and(|(x, y)| r.contains(x, y));
        // The list.
        for (i, r) in layout.sensor_rows.iter().enumerate() {
            let selected = self.cur_sensor == Some(i);
            if selected {
                p.rbox(*r, 5.0, mix(pal.accent, pal.page, 0.86));
            } else if hovered(*r) {
                p.rbox(*r, 5.0, pal.hover);
            }
            let Some(sensor) = self.edit.sensors.get(i) else { continue };
            let kind = match &sensor.kind {
                SensorKind::TimeAverage { .. } => "time avg",
                SensorKind::ExponentialMovingAvg { .. } => "EMA",
                SensorKind::Mix { mix_function, .. } => match mix_function {
                    MixFunction::Min => "mix min",
                    MixFunction::Max => "mix max",
                    MixFunction::Delta => "mix delta",
                    MixFunction::Avg => "mix avg",
                    MixFunction::Sum => "mix sum",
                },
            };
            p.text(Face::Ui, 12.5, r.x + 8.0, r.cy(), &sensor.name, pal.text, r.w - 90.0);
            p.text_right(Face::Ui, 11.0, r.right() - 8.0, r.cy(), kind, pal.muted);
        }
        // The list's buttons.
        let none = self.cur_sensor.is_none();
        button::draw(
            p,
            &pal,
            layout.add_sensor,
            "Add sensor",
            Kind::Secondary,
            ButtonLook {
                hovered: hovered(layout.add_sensor),
                pressed: self.pressed.is(&T::AddSensor),
                focused: ring(T::AddSensor),
                high_contrast: hc,
                ..ButtonLook::default()
            },
        );
        button::draw(
            p,
            &pal,
            layout.remove_sensor,
            "Remove",
            Kind::Secondary,
            ButtonLook {
                hovered: hovered(layout.remove_sensor),
                pressed: self.pressed.is(&T::RemoveSensor),
                focused: ring(T::RemoveSensor),
                disabled: none,
                high_contrast: hc,
                ..ButtonLook::default()
            },
        );
        // The editor.
        if none {
            return;
        }
        let is_mix = self.kind_dd.selected_value() == Some(&2);
        for (label, r) in [("Name", layout.s_name), ("Kind", layout.s_kind)] {
            p.text(Face::Ui, 12.0, r.x - 70.0, r.cy(), label, pal.muted, 64.0);
        }
        if is_mix {
            p.text(Face::Ui, 12.0, layout.s_mixfn.x - 70.0, layout.s_mixfn.cy(), "Function", pal.muted, 64.0);
            let first_chip = layout.s_chips.first().copied().unwrap_or(layout.s_add_source);
            p.text(Face::Ui, 12.0, first_chip.x - 70.0, first_chip.cy(), "Sources", pal.muted, 64.0);
        } else {
            p.text(Face::Ui, 12.0, layout.s_source.x - 70.0, layout.s_source.cy(), "Source", pal.muted, 64.0);
            p.text(Face::Ui, 11.0, layout.s_window.x, layout.s_window.y - 8.0, "Window s", pal.muted, 150.0);
        }
        {
            // A text field's focused look follows a click, not only the keyboard.
            let focused = self.focus.is_focused(T::SensorName) && window_focused;
            field::draw(
                p,
                &pal,
                layout.s_name,
                &mut self.s_name,
                field::Look { focused, high_contrast: hc, ..field::Look::default() },
                caret_on && focused,
            );
        }
        dropdown::draw_dropdown(
            p,
            &pal,
            layout.s_kind,
            &self.kind_dd,
            DropdownLook { hovered: hovered(layout.s_kind), focused: ring(T::KindDd), disabled: false },
        );
        if is_mix {
            dropdown::draw_dropdown(
                p,
                &pal,
                layout.s_mixfn,
                &self.mixfn_dd,
                DropdownLook { hovered: hovered(layout.s_mixfn), focused: ring(T::MixFnDd), disabled: false },
            );
            for (i, r) in layout.s_chips.iter().enumerate() {
                let Some(chip) = self.chips.get(i) else { continue };
                let remove = chip.remove_rect(*r);
                let over_remove = pointer.is_some_and(|(x, y)| remove.is_some_and(|rm| rm.contains(x, y)));
                chip::draw(
                    p,
                    &pal,
                    *r,
                    chip,
                    mdshared_ui::controls::ChoiceLook {
                        hovered: over_remove,
                        focused: false,
                        high_contrast: hc,
                        ..mdshared_ui::controls::ChoiceLook::default()
                    },
                );
            }
            if layout.s_add_source.w > 0.0 {
                dropdown::draw_dropdown(
                    p,
                    &pal,
                    layout.s_add_source,
                    &self.add_source_dd,
                    DropdownLook {
                        hovered: hovered(layout.s_add_source),
                        focused: ring(T::AddSource),
                        disabled: self.add_source_dd.options().is_empty(),
                    },
                );
            }
        } else {
            dropdown::draw_dropdown(
                p,
                &pal,
                layout.s_source,
                &self.source_dd,
                DropdownLook { hovered: hovered(layout.s_source), focused: ring(T::SourceDd), disabled: false },
            );
            let focused = self.focus.is_focused(T::Window) && window_focused;
            let nlook = number::Look {
                focused,
                hovered: hover_number(layout.s_window, pointer),
                high_contrast: hc,
                disabled: false,
            };
            number::draw(p, &pal, layout.s_window, &mut self.nf_window, nlook, caret_on && focused);
        }
        // The open drop-down menus, over everything.
        let page = Rect::new(0.0, 0.0, layout.win_w, layout.win_h);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.kind_dd, page);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.mixfn_dd, page);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.source_dd, page);
        dropdown::draw_dropdown_menu(p, &pal, &mut self.add_source_dd, page);
    }

    fn draw_channels(&mut self, p: &mut Painter, layout: &Layout, caret_on: bool, window_focused: bool) {
        let pal = self.pal;
        let hc = self.high_contrast;
        let pointer = self.pointer;
        let ring = |t: T| self.focus.ring_visible(t) && window_focused;
        let hovered = |r: Rect| pointer.is_some_and(|(x, y)| r.contains(x, y));
        for (label, x) in [("#", PAD), ("Name", 48.0), ("Profile", 256.0), ("Floor %", 496.0)] {
            p.text(Face::Semibold, 11.0, x, layout.c_head.cy(), label, pal.muted, 150.0);
        }
        for i in 0..8 {
            let r = Rect::new(PAD, layout.c_name[i].y, layout.win_w - 2.0 * PAD, FIELD_H);
            if i % 2 == 1 {
                p.fill(r, mix(pal.page, pal.pane, 0.5));
            }
            p.text(Face::Mono, 12.0, PAD, r.cy(), &format!("{}", i + 1), pal.muted, 24.0);
            let floor = logic::min_duty_floor(i as u8);
            let name_focused = self.focus.is_focused(T::ChanName(i)) && window_focused;
            field::draw(
                p,
                &pal,
                layout.c_name[i],
                &mut self.c_name[i],
                field::Look { focused: name_focused, high_contrast: hc, ..field::Look::default() },
                caret_on && name_focused,
            );
            dropdown::draw_dropdown(
                p,
                &pal,
                layout.c_profile[i],
                &self.c_profile[i],
                DropdownLook { hovered: hovered(layout.c_profile[i]), focused: ring(T::ChanProfile(i)), disabled: false },
            );
            let min_focused = self.focus.is_focused(T::ChanMin(i)) && window_focused;
            let nlook = number::Look {
                focused: min_focused,
                hovered: hover_number(layout.c_min[i], pointer),
                high_contrast: hc,
                disabled: false,
            };
            number::draw(p, &pal, layout.c_min[i], &mut self.c_min[i], nlook, caret_on && min_focused);
            if floor > 0 {
                p.text(Face::Ui, 11.0, layout.c_min[i].right() + 8.0, r.cy(), &format!("min {floor}"), pal.muted, 60.0);
            }
        }
        // The open drop-down menus, over everything.
        let page = Rect::new(0.0, 0.0, layout.win_w, layout.win_h);
        for dd in &mut self.c_profile {
            dropdown::draw_dropdown_menu(p, &pal, dd, page);
        }
    }

    fn draw_footer(&mut self, p: &mut Painter, layout: &Layout, window_focused: bool) {
        let pal = self.pal;
        let hc = self.high_contrast;
        let pointer = self.pointer;
        let ring = |t: T| self.focus.ring_visible(t) && window_focused;
        let hovered = |r: Rect| pointer.is_some_and(|(x, y)| r.contains(x, y));
        // The message line: the validation errors first; then the save state, with the load
        // error kept in front of it until a save succeeds (the file on disk is not ours).
        if !self.errors.is_empty() {
            let more = if self.errors.len() > 1 {
                format!(" (+ {} more)", self.errors.len() - 1)
            } else {
                String::new()
            };
            let text = format!("{}{more}", self.errors[0]);
            p.text(Face::Ui, 12.0, layout.errors.x, layout.errors.cy(), text.trim(), pal.danger, layout.errors.w);
        } else {
            let state = logic::footer_state(self.dirty, self.fresh, self.load_error.as_deref());
            p.text(Face::Ui, 12.0, layout.footer_line.x, layout.footer_line.cy(), &state, pal.muted, layout.footer_line.w);
        }
        button::draw(
            p,
            &pal,
            layout.revert,
            self.revert_btn.text(),
            self.revert_btn.kind(),
            ButtonLook {
                hovered: hovered(layout.revert),
                pressed: self.pressed.is(&T::Revert),
                focused: ring(T::Revert),
                high_contrast: hc,
                ..ButtonLook::default()
            },
        );
        button::draw(
            p,
            &pal,
            layout.apply,
            self.apply_btn.text(),
            self.apply_btn.kind(),
            ButtonLook {
                hovered: hovered(layout.apply),
                pressed: self.pressed.is(&T::Apply),
                focused: ring(T::Apply),
                disabled: !self.dirty,
                high_contrast: hc,
                ..ButtonLook::default()
            },
        );
    }

    /// Every field input's timer, each under its own name: the inputs answer `Unused` for
    /// other timers' names, so this costs one name compare per field, and only fires while a
    /// field is actually being edited.
    fn field_timers(&mut self, cx: &mut Cx<'_, ()>, name: &str, layout: Option<&Layout>) {
        let Some(layout) = layout else {
            return;
        };
        let scale = cx.scale();
        {
            let area = self.s_name.input_area(layout.s_name, scale);
            self.in_s_name.on_timer(cx, self.s_name.field_mut(), area, name);
        }
        for i in 0..8 {
            let area = self.c_name[i].input_area(layout.c_name[i], scale);
            self.in_c_name[i].on_timer(cx, self.c_name[i].field_mut(), area, name);
        }
        for (t, r) in [
            (T::Deviance, layout.deviance),
            (T::Delay, layout.delay),
            (T::StepMax, layout.smax),
            (T::StepMaxDec, layout.smaxdec),
            (T::StepMin, layout.smin),
            (T::Window, layout.s_window),
        ] {
            let (nf, input) = self.number_pair_mut(t);
            let area = nf.input_area(r, scale);
            input.on_timer(cx, nf.field_mut(), area, name);
        }
        for (i, r) in layout.c_min.iter().enumerate() {
            let (nf, input) = self.number_pair_mut(T::ChanMin(i));
            let area = nf.input_area(*r, scale);
            input.on_timer(cx, nf.field_mut(), area, name);
        }
    }

    fn save_place(&mut self) {
        let (Some(path), Some(value)) = (&self.place_path, self.saver.saved()) else {
            return;
        };
        let mut writer = mdshared_app::settings::Writer::new("window");
        writer.line("place", value);
        let _ = mdshared_app::settings::write_atomic(path, &writer.finish());
    }
}

fn committed(nf: &mut NumberField) -> Option<f64> {
    match nf.commit() {
        number::Outcome::Changed(v) => Some(v),
        _ => None,
    }
}

/// Routes one drop-down and closes its list cleanly: a press that dismissed the list asks the
/// host to forget the click, so the dismissing press is not the first half of a double click
/// on whatever lies under it (rule 5).
fn dropdown_event<T>(
    cx: &mut Cx<'_, ()>,
    dd: &mut Dropdown<T>,
    r: Rect,
    focused: bool,
    e: &Event,
) -> dropdown::InputOutcome<usize> {
    let was_open = dd.is_open();
    let outcome = dd.input_event(cx, r, focused, e);
    if was_open && !dd.is_open() && outcome.taken() {
        cx.forget_click();
    }
    outcome
}
fn hover_number(r: Rect, pointer: Option<(f32, f32)>) -> number::Hit {
    let Some((x, y)) = pointer else {
        return number::Hit::Outside;
    };
    if !r.contains(x, y) {
        return number::Hit::Outside;
    }
    if x >= r.right() - number::BUTTONS_W {
        if y < r.cy() {
            number::Hit::Up
        } else {
            number::Hit::Down
        }
    } else {
        number::Hit::Text
    }
}

fn union(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    Some(rects[1..].iter().fold(*first, |acc, r| {
        let x = acc.x.min(r.x);
        let y = acc.y.min(r.y);
        Rect::new(x, y, acc.right().max(r.right()) - x, acc.bottom().max(r.bottom()) - y)
    }))
}

/// The parts of a tick's redraw: the sensors' values, or one channel's cells.
fn sensor_values_changed(old: Option<&StatusBlock>, new: Option<&StatusBlock>) -> bool {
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
                || a.pwm_raw != b.pwm_raw
                || a.manual != b.manual
                || a.controlled != b.controlled
                || a.target_duty.to_bits() != b.target_duty.to_bits()
                || a.applied_duty.to_bits() != b.applied_duty.to_bits()
        }
        _ => true,
    }
}

fn channel_marker_changed(
    old: Option<&StatusBlock>,
    new: Option<&StatusBlock>,
    channel: Option<usize>,
) -> bool {
    let Some(channel) = channel else {
        return false;
    };
    match (old, new) {
        (Some(a), Some(b)) => {
            a.channels[channel].applied_duty.to_bits() != b.channels[channel].applied_duty.to_bits()
        }
        _ => true,
    }
}

impl App for FanApp {
    type Message = ();

    fn start(&mut self, cx: &mut Cx<'_, ()>) {
        // The first palette follows the system's contrast theme too (rule 8): read it here,
        // where the host can answer, and keep it through later Theme events.
        self.high_contrast = cx.high_contrast();
        if self.high_contrast {
            self.pal = palette_for(self.pal.dark, true);
        }
        if let Some(saved) = &self.place_value {
            cx.restore_place(saved);
        }
        // The first status now, so the first visible frame has values in it.
        let layout = self.layout.take();
        self.on_tick(cx, layout.as_ref());
        self.layout = layout;
        self.arm_tick(cx);
        if let Some(s) = self.seconds {
            cx.timer_at("close", cx.now() + Duration::from_secs(s));
        }
    }

    fn event(&mut self, cx: &mut Cx<'_, ()>, e: Event) {
        // The layout is borrowed for the whole event, not cloned per arm: take it out, handle,
        // put it back.
        let mut layout = self.layout.take();
        self.handle_event(cx, e, &mut layout);
        self.layout = layout;
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, ()>, name: &str) {
        let layout = self.layout.take();
        match name {
            "tick" => {
                self.on_tick(cx, layout.as_ref());
                // The host keeps the window's size while it is minimized and sends no Resize,
                // so `is_minimized` is the check that actually sees the state; `hidden` sees
                // the app's own hide. Either way the 1 s values are not wanted.
                let minimized = cx.window().is_minimized() == Some(true);
                let (w, h) = cx.size();
                if cx.hidden() || minimized || w <= 0.0 || h <= 0.0 {
                    self.tick_armed = false; // minimized or hidden: no more waking for values
                } else {
                    self.arm_tick(cx);
                }
            }
            "close" => cx.exit(),
            "place" => {
                if let Some(value) = self.saver.capture(cx.now(), cx.window()) {
                    self.place_value = Some(value);
                    self.save_place();
                }
            }
            _ => self.field_timers(cx, name, layout.as_ref()),
        }
        self.layout = layout;
    }

    fn draw(&mut self, cx: &mut Cx<'_, ()>, p: &mut Painter, _damage: Rect) {
        let (w, h) = cx.size();
        // The focused field's caret blink: asked here, where the host has begun the frame, and
        // only while the window has the keyboard. The system can disable blinking
        // (`caret_blink_time` answering None): the caret then stands still while it is in.
        let mut caret_on = false;
        let field = self
            .focus
            .focused()
            .filter(|t| t.is_number() || matches!(t, T::SensorName | T::ChanName(_)));
        if let Some(t) = field
            && cx.focused()
        {
            let area = self.text_surface_rect(t);
            match self.blink {
                Some(period) => {
                    caret_on = cx.anim().blink("caret", period, period);
                    if let Some(area) = area {
                        cx.animating(area);
                    }
                }
                None => caret_on = true,
            }
        }
        self.draw_all(p, w, h, caret_on, cx.focused());
        // Windows 11's snap layouts over the maximize button, clear of the resize band.
        if !chrome::NATIVE_FRAME {
            let mut max = chrome::win_button_rect(w, 1);
            if !cx.maximized() {
                max.y += window::EDGE;
                max.h -= window::EDGE;
            }
            cx.set_maximize_button(Some(max));
        }
    }
}

/// The palette for a darkness and the system's contrast theme.
fn palette_for(dark: bool, high_contrast: bool) -> Palette {
    if high_contrast {
        if dark {
            mdshared_ui::tokens::HIGH_CONTRAST_DARK
        } else {
            mdshared_ui::tokens::HIGH_CONTRAST_LIGHT
        }
    } else if dark {
        DARK
    } else {
        LIGHT
    }
}

impl FanApp {
    fn handle_event(&mut self, cx: &mut Cx<'_, ()>, e: Event, layout: &mut Option<Layout>) {
        // The window lost a press (no release is coming), the keyboard, or its scale changed:
        // let go of everything held, without acting. The event still reaches its arm below.
        if press::is_lost(&e) {
            self.let_go();
        }
        // The visible section's widgets get the pointer, key, wheel, input-method, menu-key
        // and lost-press events first; a taken event stops here. The lost ones reach every
        // section's dropdowns and field inputs, through `route_widgets`.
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
                if self.section == CURVES && self.graph_event(cx, layout, &e) {
                    return;
                }
                // A cursor left over from the graph's points: put the arrow back.
                if self.last_cursor != mdshared_ui::cursor::Cursor::Default {
                    cx.set_cursor(mdshared_ui::cursor::Cursor::Default);
                    self.last_cursor = mdshared_ui::cursor::Cursor::Default;
                }
                let target = self.plain_target(layout, x, y);
                // The segment bar's and the buttons' hovers redraw only themselves.
                let hover_seg = match target {
                    Some(T::Seg(i)) => Some(i),
                    _ => None,
                };
                if hover_seg != self.hover_seg || target != self.hover_target {
                    if let Some(old) = self.hover_target {
                        self.redraw_target(cx, layout, old);
                    }
                    self.hover_target = target;
                    self.hover_seg = hover_seg;
                    if let Some(t) = target {
                        self.redraw_target(cx, layout, t);
                    }
                }
                // The number fields' hover looks (a button column lights up).
                let hit = self.hover_number_target(layout, x, y);
                if hit != self.hover_num {
                    if let Some((t, _)) = self.hover_num {
                        self.redraw_number_field(cx, layout, t);
                    }
                    self.hover_num = hit;
                    if let Some((t, _)) = hit {
                        self.redraw_number_field(cx, layout, t);
                    }
                }
            }
            Event::PointerLeave => {
                self.pointer = None;
                self.hover_seg = None;
                self.hover_target = None;
                self.hover_num = None;
                if self.last_cursor != mdshared_ui::cursor::Cursor::Default {
                    self.last_cursor = mdshared_ui::cursor::Cursor::Default;
                }
                cx.request_redraw_all();
            }
            Event::Press { x, y, button, clicks } => {
                let Some(layout) = layout.as_ref() else { return };
                if self.section == CURVES && self.graph_event(cx, layout, &e) {
                    return;
                }
                let target = self.plain_target(layout, x, y);
                if let Some(t) = target
                    && button == MouseButton::Left
                {
                    self.pressed.press(t);
                    self.redraw_target(cx, layout, t);
                    // A press gives the control the keyboard (except the caption buttons,
                    // which are not Tab stops).
                    if !matches!(t, T::Caption(_)) {
                        self.set_focus(cx, Some(t));
                        self.focus.pointer_used();
                    }
                }
                // The bare title row: drag, or double click for maximize/restore.
                if target.is_none() && y < chrome::TITLE_H {
                    if clicks == 2 && button == MouseButton::Left {
                        cx.title_double_click();
                    } else {
                        cx.drag_window();
                    }
                }
            }
            Event::Release { x, y, button } => {
                let Some(layout) = layout.as_ref() else { return };
                let target = self.plain_target(layout, x, y);
                if let Some(t) = target {
                    self.redraw_target(cx, layout, t);
                }
                if let Some(t) = self.pressed.release(target.as_ref())
                    && button == MouseButton::Left
                {
                    self.activate(cx, t);
                }
            }
            Event::Wheel { .. } => {
                // A number field takes the wheel only while it has the keyboard, inside
                // `route_widgets` (called before this match).
            }
            Event::Text(_) | Event::Preedit(_) => {
                // The input method's text, routed above.
            }
            Event::Key(ref k) => {
                if k.name == Some(KeyName::Tab) && !k.mods.ctrl && !k.mods.alt {
                    // Commit a number field the keyboard leaves, then move.
                    if let Some(old) = self.focus.focused()
                        && old.is_number()
                    {
                        self.apply_number_target(old);
                    }
                    self.focus.tab(k.mods.shift);
                    self.update_ime(cx);
                    cx.request_redraw_all();
                    return;
                }
                if k.name == Some(KeyName::Escape) && !k.repeat && self.focus.focused().is_some() {
                    if let Some(t) = self.focus.focused()
                        && t.is_number()
                    {
                        self.apply_number_target(t);
                    }
                    self.set_focus(cx, None);
                    cx.request_redraw_all();
                    return;
                }
                let Some(t) = self.focus.focused() else { return };
                let Some(name) = k.name.as_ref() else { return };
                match t {
                    T::Seg(_) => {
                        if !k.repeat
                            && let Some(next) = segments::selector_key(Some(self.section), SECTIONS.len(), name)
                        {
                            self.focus.key_used();
                            self.activate(cx, T::Seg(next));
                        }
                    }
                    T::Graph => {
                        self.focus.key_used();
                        if let Some(layout) = layout.as_ref() {
                            self.graph_event(cx, layout, &e);
                        }
                    }
                    T::Apply | T::Revert | T::AddSensor | T::RemoveSensor | T::SensorRow(_)
                        if !k.repeat && button::key(name, k.mods) =>
                    {
                        self.focus.key_used();
                        self.activate(cx, t);
                    }
                    _ => {}
                }
            }
            Event::Resize { w, h } => {
                // A minimized window reports a size of zero and sends no Resize while it
                // stays down: this one is the restore, so the tick goes back on.
                if !self.tick_armed && w > 0.0 && h > 0.0 && !cx.hidden() {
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
                self.pal = palette_for(dark, self.high_contrast);
                cx.set_dark(dark);
                cx.request_redraw_all();
            }
            Event::Contrast(on) => {
                self.high_contrast = on;
                self.pal = palette_for(self.pal.dark, on);
                cx.request_redraw_all();
            }
            Event::Focus(focused) => {
                if !focused {
                    // The field inputs and dropdowns cancelled on this event through their
                    // routes; drop what the app itself holds.
                    self.let_go();
                } else {
                    // Backstop for the tick: a restore that arrives without a Resize.
                    if !self.tick_armed {
                        self.arm_tick(cx);
                    }
                    self.update_ime(cx);
                }
                cx.request_redraw_all();
            }
            Event::CloseRequested => self.close_window(cx),
            Event::MenuKey { .. } => {
                // The widgets' routes ran before this match. The graph's selected point:
                if self.section == CURVES
                    && self.focus.is_focused(T::Graph)
                    && let Some(layout) = layout.as_ref()
                {
                    self.graph_event(cx, layout, &e);
                }
            }
            _ => {}
        }
    }

    /// Closing the window: the place captured and written first, then the process exits. The
    /// caption's Close takes the same path as the system close request.
    fn close_window(&mut self, cx: &mut Cx<'_, ()>) {
        if let Some(value) = self.saver.capture_now(cx.window()) {
            self.place_value = Some(value);
            self.save_place();
        }
        cx.exit();
    }
}

impl FanApp {
    fn redraw_target(&self, cx: &mut Cx<'_, ()>, layout: &Layout, t: T) {
        let r = match t {
            T::Caption(cap) => chrome::win_button_rect(layout.win_w, match cap {
                Cap::Close => 0,
                Cap::Max => 1,
                Cap::Min => 2,
            }),
            T::Seg(i) => layout.segs.get(i).copied().unwrap_or_default(),
            T::SensorRow(i) => layout.sensor_rows.get(i).copied().unwrap_or_default(),
            T::AddSensor => layout.add_sensor,
            T::RemoveSensor => layout.remove_sensor,
            T::Apply => layout.apply,
            T::Revert => layout.revert,
            _ => return,
        };
        if r.w > 0.0 {
            cx.request_redraw(r.inset(-4.0));
        }
    }

    /// The number field the pointer is over (of the visible section's fields), and the part.
    fn hover_number_target(&self, layout: &Layout, x: f32, y: f32) -> Option<(T, number::Hit)> {
        let check = |t: T, r: Rect| (r.contains(x, y) && r.w > 0.0).then_some((t, hover_number(r, Some((x, y)))));
        match self.section {
            CURVES => {
                let standard = self.ftype_dd.selected_value() != Some(&1);
                [
                    (T::Deviance, layout.deviance),
                    (T::Delay, layout.delay),
                    (T::StepMax, layout.smax),
                    (T::StepMaxDec, layout.smaxdec),
                    (T::StepMin, layout.smin),
                ]
                .into_iter()
                .filter(|&(t, _)| standard || !matches!(t, T::Deviance | T::Delay))
                .find_map(|(t, r)| check(t, r))
            }
            SENSORS if self.kind_dd.selected_value() != Some(&2) => check(T::Window, layout.s_window),
            CHANNELS => (0..8).find_map(|i| check(T::ChanMin(i), layout.c_min[i])),
            _ => None,
        }
    }

    fn redraw_number_field(&self, cx: &mut Cx<'_, ()>, layout: &Layout, t: T) {
        let r = match t {
            T::Deviance => layout.deviance,
            T::Delay => layout.delay,
            T::StepMax => layout.smax,
            T::StepMaxDec => layout.smaxdec,
            T::StepMin => layout.smin,
            T::Window => layout.s_window,
            T::ChanMin(i) => layout.c_min[i],
            _ => return,
        };
        if r.w > 0.0 {
            cx.request_redraw(r.inset(-4.0));
        }
    }

    fn place_changed(&mut self, cx: &mut Cx<'_, ()>) -> Option<std::time::Instant> {
        if self.place_path.is_some() {
            Some(self.saver.changed(cx.now()))
        } else {
            None
        }
    }
}

/// The window's host configuration.
pub fn host_config(title: &str) -> HostConfig {
    let dark = mdshared_ui::platform::system_is_dark();
    // 600 tall: the Curves section's Step fields end 6 px above the footer band's top, so
    // nothing below this height can be laid out without overlap.
    HostConfig::new(title)
        .size(W, H)
        .min_size(760.0, 600.0)
        .app_id("fanctl")
        .dark(dark)
        .background_from_env()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_text::Bitmap;

    /// The minimum window the host allows: every section's widgets stay inside it and clear of
    /// the footer band (finding 8: at the old minimum of 520 the Step fields overlapped).
    #[test]
    fn the_minimum_window_lays_nothing_over_the_footer() {
        for (w, h) in [(760.0, 600.0), (W, H), (1000.0, 700.0)] {
            let mut bmp = Bitmap::new(w as u32, h as u32);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            let layout = Layout::compute(&mut p, w, h, 6, 4, &[]);
            let footer_top = layout.errors.y.min(layout.apply.y);
            // The Curves section is the tallest: its fields must end above the footer.
            let fields_bottom = layout
                .deviance
                .bottom()
                .max(layout.delay.bottom())
                .max(layout.smax.bottom())
                .max(layout.smaxdec.bottom())
                .max(layout.smin.bottom());
            assert!(fields_bottom <= footer_top, "{w}x{h}: step fields end at {fields_bottom}, the footer starts at {footer_top}");
            assert!(layout.graph.bottom() <= layout.deviance.y);
            // The Overview's channel table fits above the footer.
            assert!(
                layout.chan_rows[7].bottom() <= footer_top,
                "{w}x{h}: channel rows end at {}, the footer starts at {footer_top}",
                layout.chan_rows[7].bottom()
            );
            // The Sensors list's buttons and the Channels rows too.
            assert!(layout.add_sensor.bottom() <= footer_top);
            assert!(layout.c_min[7].bottom() <= footer_top);
            // And the footer's own buttons are inside the window.
            assert!(layout.apply.bottom() <= h);
            assert!(layout.revert.right() <= w);
        }
    }
}
