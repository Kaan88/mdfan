//! Where everything is on the window for one frame: every rectangle the pages draw into and the
//! events hit-test in, worked out from the window's size and what is shown. One grid throughout
//! (the title row, the rail, a 24 px page padding, the 56 px footer), so the same rectangles
//! serve the default and the least window.
//!
//! The painter is used to measure text only; nothing is drawn, and nothing is remembered here
//! between frames. The window keeps the last layout for its events and lays out again for every
//! frame, so a resize or a change of what is shown needs no telling.
//!
//! Deliberately not here: what anything says (the models in `logic`), and what a tick redraws
//! (the window compares its models and names these rectangles).

use fanctl_core::config::CHANNEL_COUNT;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox;
use mdshared_ui::controls::chip::HEIGHT as CHIP_H;
use mdshared_ui::controls::display::{StatusBadge, StatusTone, status_badge_width};
use mdshared_ui::dropdown::DROPDOWN_H;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap};
use mdshared_ui::segments;

use super::{FanApp, T};
use crate::logic::{self, Page};

/// A row of the sensor list: a name over its kind.
pub const SENSOR_ROW_H: f32 = 38.0;
/// The width of a response sentence's number fields.
const SENTENCE_FIELD_W: f32 = 58.0;
/// The label column of the sensor editor.
const LABEL_W: f32 = 150.0;
/// Below this page width the response block goes under the input instead of beside it (the
/// two sentences need some 560 px).
const STACK_BELOW: f32 = 820.0;

/// Every rectangle of the current frame. A part that is not shown has a rectangle of zero
/// width, which no point is in and in which nothing is drawn.
#[derive(Clone, Debug)]
pub struct Layout {
    pub w: f32,
    /// The window's chrome.
    pub content: Rect,
    pub rail: Rect,
    pub rail_rows: Vec<Rect>,
    /// The page's own edges: its left and right, its width, and where its content must end
    /// (above the footer; at the bottom margin on the Overview, which has none).
    pub left: f32,
    pub right: f32,
    pub width: f32,
    pub bottom: f32,
    pub footer_top: f32,
    /// The page's heading row.
    pub head: Rect,
    // The Overview's header: what is right of the heading.
    pub head_right: Rect,
    pub head_sub_right: f32,
    pub badge: Rect,
    pub poll: Rect,
    pub pause: Rect,
    // Overview
    pub banner: Rect,
    pub banner_action: Option<Rect>,
    pub setup_banner: Rect,
    pub find_fans: Rect,
    pub organize: Rect,
    pub start_stop: Rect,
    /// Start / Stop: opens the Measure view, and fills Start and Stop from what it found.
    pub measure: Rect,
    pub use_measured: Rect,
    /// The Measure view: every fan, and one per row.
    pub measure_all: Rect,
    pub m_fan: [Rect; CHANNEL_COUNT],
    pub thresholds: [[Rect; 3]; CHANNEL_COUNT],
    pub order: [usize; CHANNEL_COUNT],
    pub handle: [Rect; CHANNEL_COUNT],
    pub swatch: [Rect; CHANNEL_COUNT],
    pub c_group: [Rect; CHANNEL_COUNT],
    pub(super) setup: super::setup::SetupLayout,
    pub(super) configurations: super::configurations::ConfigLayout,
    pub plan: logic::TilePlan,
    pub tiles: Vec<Rect>,
    pub fan_card: Rect,
    pub fan_head: Rect,
    pub fan_rows: Vec<Rect>,
    pub overview_visible: std::ops::Range<usize>,
    pub grid: logic::FanGrid,
    // Curves
    pub selector: Rect,
    pub segs: Vec<Rect>,
    pub profile_picker: Rect,
    pub curve_name: Rect,
    pub(super) typed: super::curve_types::Fields,
    pub add_curve: Rect,
    pub duplicate_curve: Rect,
    pub delete_curve: Rect,
    pub drives: Rect,
    pub nvidia: Rect,
    pub stacked: bool,
    pub plot_card: Rect,
    pub point_label: Rect,
    pub point_temp: Rect,
    pub point_duty: Rect,
    pub remove_point: Rect,
    pub plot: Rect,
    pub axis: (f32, f32),
    pub settings: Rect,
    pub input_caption: Rect,
    pub input_dd: Rect,
    pub input_now: Rect,
    pub resp_caption: Rect,
    pub resp_labels: [Rect; 2],
    /// The response's number fields: deviance up, delay up, step up, deviance down, delay
    /// down, step down, skip up, skip down (each zero-width when not shown).
    pub resp_fields: [Rect; 8],
    /// "Skip the temperature band at the curve's ends" (a Standard response only).
    pub limit_check: Rect,
    pub kind_dd: Rect,
    pub resp_note: Rect,
    // Sensors
    pub history_card: Rect,
    pub history_plot: Rect,
    pub history_series: Rect,
    pub history_metric: Rect,
    pub history_range: Rect,
    pub history_legend: Rect,
    pub history_legend_columns: usize,
    pub list: Rect,
    pub list_rows: Rect,
    pub list_view: f32,
    pub sensor_rows: Vec<Rect>,
    pub list_scrollbar: Option<(Rect, Rect)>,
    pub tray_settings: Rect,
    pub add_sensor: Rect,
    pub remove_sensor: Rect,
    pub editor: Rect,
    pub se_head: Rect,
    pub s_body: Rect,
    pub s_scroll_max: f32,
    pub s_scrollbar: Option<(Rect, Rect)>,
    pub s_name: Rect,
    pub s_kind: Rect,
    pub s_source: Rect,
    pub s_mixfn: Rect,
    pub s_window: Rect,
    pub s_window_hint: Rect,
    pub s_chips: Vec<Rect>,
    pub s_add_source: Rect,
    pub s_note: Rect,
    // Fans
    pub f_card: Rect,
    pub f_cols: logic::FansCols,
    pub c_name: [Rect; CHANNEL_COUNT],
    pub c_profile: [Rect; CHANNEL_COUNT],
    pub c_min: [Rect; CHANNEL_COUNT],
    pub c_tach: [Rect; CHANNEL_COUNT],
    pub c_identify: [Option<Rect>; CHANNEL_COUNT],
    pub c_reading: [Rect; CHANNEL_COUNT],
    pub c_pump_chip: [Option<Rect>; CHANNEL_COUNT],
    pub f_visible: std::ops::Range<usize>,
    pub f_note: Rect,
    pub(super) window_settings: super::settings::Areas,
    // The footer
    pub footer: Rect,
    pub footer_text: Rect,
    pub apply: Rect,
    pub revert: Rect,
}

impl Layout {
    /// Lays the window out: everything `app` shows in a window `w` by `h`.
    pub fn compute(p: &mut Painter, app: &FanApp, w: f32, h: f32) -> Layout {
        let mut l = Layout::blank(w, h);
        let content = logic::content_rect(w, h);
        l.content = content;
        l.left = content.x + logic::PAD;
        l.right = l.left + logic::page_width(w);
        l.width = l.right - l.left;
        l.rail = super::ui::rail_area(h);
        l.rail_rows = app.rail.layout(l.rail, &super::ui::rail_look(&app.pal, app.high_contrast));
        l.head = Rect::new(l.left, content.y, l.width, 50.0);
        if app.configurations_open() {
            l.configurations = super::configurations::ConfigLayout::new(p, &l, app);
        } else {
            match app.page {
                Page::Overview => l.overview(p, app),
                Page::Curves => l.curves(p, app),
                Page::Sensors => l.sensors(p, app),
                Page::Fans if app.wizard.is_some() => l.setup = super::setup::SetupLayout::new(&l, app),
                Page::Fans => l.fans(p, app),
                Page::Settings => l.window_settings = super::settings::Areas::new(p, &l, &app.settings),
            }
            if app.page.edits() && app.wizard.is_none() {
                l.footer_of(p, app);
            }
        }
        l
    }

    fn blank(w: f32, h: f32) -> Layout {
        Layout {
            window_settings: super::settings::Areas::default(),
            w,
            content: Rect::default(),
            rail: Rect::default(),
            rail_rows: Vec::new(),
            left: 0.0,
            right: 0.0,
            width: 0.0,
            bottom: h - logic::PAD,
            footer_top: logic::footer_top(h),
            head: Rect::default(),
            head_right: Rect::default(),
            head_sub_right: 0.0,
            badge: Rect::default(),
            poll: Rect::default(),
            pause: Rect::default(),
            banner: Rect::default(),
            banner_action: None,
            setup_banner: Rect::default(),
            find_fans: Rect::default(),
            organize: Rect::default(),
            start_stop: Rect::default(),
            measure: Rect::default(),
            use_measured: Rect::default(),
            measure_all: Rect::default(),
            m_fan: [Rect::default(); CHANNEL_COUNT],
            thresholds: [[Rect::default(); 3]; CHANNEL_COUNT],
            order: std::array::from_fn(|i|i),
            handle: [Rect::default();CHANNEL_COUNT],
            swatch: [Rect::default(); CHANNEL_COUNT],
            c_group: [Rect::default();CHANNEL_COUNT],
            setup: super::setup::SetupLayout::default(),
            configurations: super::configurations::ConfigLayout::default(),
            plan: logic::tile_plan(0.0, 0.0, 0, 0),
            tiles: Vec::new(),
            fan_card: Rect::default(),
            fan_head: Rect::default(),
            fan_rows: Vec::new(),
            overview_visible: 0..0,
            grid: logic::fan_grid(Rect::default(), 0),
            selector: Rect::default(),
            segs: Vec::new(),
            profile_picker: Rect::default(),
            curve_name: Rect::default(),
            typed: Default::default(),
            add_curve: Rect::default(),
            duplicate_curve: Rect::default(),
            delete_curve: Rect::default(),
            drives: Rect::default(),
            nvidia: Rect::default(),
            stacked: false,
            plot_card: Rect::default(),
            point_label: Rect::default(),
            point_temp: Rect::default(),
            point_duty: Rect::default(),
            remove_point: Rect::default(),
            plot: Rect::default(),
            axis: (logic::TEMP_MIN, logic::TEMP_DEFAULT_MAX),
            settings: Rect::default(),
            input_caption: Rect::default(),
            input_dd: Rect::default(),
            input_now: Rect::default(),
            resp_caption: Rect::default(),
            resp_labels: [Rect::default(); 2],
            resp_fields: [Rect::default(); 8],
            limit_check: Rect::default(),
            kind_dd: Rect::default(),
            resp_note: Rect::default(),
            history_card: Rect::default(),
            history_plot: Rect::default(),
            history_series: Rect::default(),
            history_metric: Rect::default(),
            history_range: Rect::default(),
            history_legend: Rect::default(),
            history_legend_columns: 1,
            list: Rect::default(),
            list_rows: Rect::default(),
            list_view: 0.0,
            sensor_rows: Vec::new(),
            list_scrollbar: None,
            tray_settings: Rect::default(),
            add_sensor: Rect::default(),
            remove_sensor: Rect::default(),
            editor: Rect::default(),
            se_head: Rect::default(),
            s_body: Rect::default(),
            s_scroll_max: 0.0,
            s_scrollbar: None,
            s_name: Rect::default(),
            s_kind: Rect::default(),
            s_source: Rect::default(),
            s_mixfn: Rect::default(),
            s_window: Rect::default(),
            s_window_hint: Rect::default(),
            s_chips: Vec::new(),
            s_add_source: Rect::default(),
            s_note: Rect::default(),
            f_card: Rect::default(),
            f_cols: logic::fans_cols(0.0, 0.0),
            c_name: [Rect::default(); CHANNEL_COUNT],
            c_profile: [Rect::default(); CHANNEL_COUNT],
            c_min: [Rect::default(); CHANNEL_COUNT],
            c_tach: [Rect::default(); CHANNEL_COUNT],
            c_identify: [None; CHANNEL_COUNT],
            c_reading: [Rect::default(); CHANNEL_COUNT],
            c_pump_chip: [None; CHANNEL_COUNT],
            f_visible: 0..0,
            f_note: Rect::default(),
            footer: Rect::default(),
            footer_text: Rect::default(),
            apply: Rect::default(),
            revert: Rect::default(),
        }
    }

    // ---- the Overview ------------------------------------------------------------------------

    fn overview(&mut self, p: &mut Painter, app: &FanApp) {
        let ov = &app.overview;
        let (left, right, width) = (self.left, self.right, self.width);
        let head_cy = self.content.y + 28.0;
        let compact_head = width < 700.0;
        // The header's right side, laid out from the right: the engine's chip, how often it
        // polls (omitted when narrow with the Pause button), and the pause button.
        let mut x = right;
        if let Some(badge) = &ov.badge {
            let shown = StatusBadge::new(&badge.label, badge.tone).glyph(tone_glyph(badge.tone));
            let badge_w = status_badge_width(p, shown);
            x -= badge_w;
            self.badge = Rect::new(x, head_cy - 10.0, badge_w, 20.0);
            x -= 14.0;
        }
        if !ov.poll.is_empty() && !(compact_head && ov.pause) {
            let poll_w = p.measure(Face::Ui, 12.0, &ov.poll);
            x -= poll_w;
            self.poll = Rect::new(x, head_cy - 10.0, poll_w, 20.0);
            x -= 14.0;
        }
        if ov.pause {
            let label = pause_label(ov.pausing, compact_head || !app.view.controlling());
            let pause_w = button::width_with_icon(p, label, Kind::Secondary);
            x -= pause_w;
            self.pause = Rect::new(x, head_cy - 14.0, pause_w, 28.0);
            x -= 14.0;
        }
        self.head_right = Rect::new(x, self.content.y, (right - x).max(0.0), 50.0);
        self.head_sub_right = x - 8.0;

        // The banner, then the tiles under it.
        let mut y = self.content.y + 50.0;
        if let Some(model) = &ov.banner {
            let bar = infobar(model);
            let bar_h = bar.height(p, width);
            self.banner = Rect::new(left, y, width, bar_h);
            self.banner_action = bar.action_rect(p, self.banner, logic::BANNER_ACTION);
            y += bar_h + 10.0;
        }
        if app.show_setup_banner() {
            self.setup_banner = Rect::new(left, y, width, 40.0);
            self.find_fans = Rect::new(right - 132.0, y + 6.0, 122.0, 28.0);
            y += self.setup_banner.h + 10.0;
        }
        let sensors = ov.tiles.len().saturating_sub(2);
        let plan = logic::tile_plan(width, self.bottom - y, sensors, ov.rows.len());
        self.plan = plan;
        let big_w = (width - plan.gap) / 2.0;
        self.tiles.push(Rect::new(left, y, big_w, plan.big_h));
        self.tiles.push(Rect::new(left + big_w + plan.gap, y, big_w, plan.big_h));
        y += plan.big_h + plan.gap;
        let cols = plan.cols.max(1);
        let small_w = (width - plan.gap * (cols - 1) as f32) / cols as f32;
        for i in 0..sensors {
            let (col, row) = (i % cols, i / cols);
            self.tiles.push(Rect::new(
                left + col as f32 * (small_w + plan.gap),
                y + row as f32 * (plan.small_h + plan.gap),
                small_w,
                plan.small_h,
            ));
        }
        y += sensors.div_ceil(cols) as f32 * (plan.small_h + plan.gap);

        // The fan headers' card runs to the bottom margin: the page has no footer.
        let card = Rect::new(left, y, width, (self.bottom - y).max(0.0));
        self.fan_card = card;
        let grid = logic::fan_grid(card, ov.rows.len());
        self.grid = grid;
        self.fan_head = Rect::new(left + 16.0, card.y, width - 32.0, grid.head_h);
        let visible = (((card.h - grid.head_h).max(0.0) / grid.row_h).floor() as usize).min(ov.rows.len());
        let first = app.overview_scroll.min(ov.rows.len() - visible);
        self.overview_visible = first..first + visible;
        self.fan_rows.resize(ov.rows.len(), Rect::default());
        self.order = super::fan_order::order(&app.edit,ov.rows.len());
        for (row, pos) in self.overview_visible.clone().enumerate() {
            let i = self.order[pos];
            self.fan_rows[i] = Rect::new(left + 16.0, grid.rows_y + grid.row_h * row as f32, width - 32.0, grid.row_h);
        }
    }

    // ---- Curves ------------------------------------------------------------------------------

    fn curves(&mut self, p: &mut Painter, app: &FanApp) {
        let (left, right, width) = (self.left, self.right, self.width);
        self.bottom = self.footer_top;
        let mut x = right;
        for (rect, label) in [
            (&mut self.delete_curve, "Delete"),
            (&mut self.duplicate_curve, "Duplicate"),
            (&mut self.add_curve, "Add curve"),
        ] {
            let w = button::width_with_icon(p, label, Kind::Secondary);
            *rect = Rect::new(x - w, self.head.cy() - 13.0, w, 30.0);
            x -= w + 8.0;
        }
        let sel_y = self.content.y + 50.0;
        let labels: Vec<&str> = app.edit.profiles.iter().map(|profile| profile.name.as_str()).collect();
        if !labels.is_empty() {
            if app.profile().is_some_and(|p| p.sensor == fanctl_core::config::SOURCE_GPU_CORE) {
                let w = mdshared_ui::controls::checkbox::width(p, "Control NVIDIA GPU 0 fans");
                self.nvidia = Rect::new(x - w, self.head.y + 13.0, w, 28.0);
            }
            let available = width * 0.6;
            let bar_w = segments::bar_width(p, &labels);
            if bar_w <= available {
                self.selector = Rect::new(left, sel_y, bar_w, 30.0);
                self.segs = segments::selector_rects(p, self.selector, &labels);
            } else {
                self.profile_picker = Rect::new(left, sel_y, available.min(236.0), 30.0);
            }
            let drives_x = self.selector.right().max(self.profile_picker.right()) + 16.0;
            self.drives = Rect::new(drives_x, sel_y, (right - drives_x).max(0.0), 30.0);
            if app.can_name_curve() {
                self.curve_name = Rect::new(drives_x + 46.0, sel_y, (self.drives.w - 46.0).min(236.0), 30.0);
            }
        }

        if labels.is_empty() { return; }
        let stacked = width < STACK_BELOW;
        self.stacked = stacked;
        // Both layouts give the ends switch its own row under the response sentences.
        let settings_h = if stacked { 230.0 } else { 196.0 };
        let plot_y = sel_y + 42.0;
        let plot_h = (self.footer_top - 14.0 - settings_h - 12.0 - plot_y).max(120.0);
        self.plot_card = Rect::new(left, plot_y, width, plot_h);
        self.settings = Rect::new(left, plot_y + plot_h + 12.0, width, settings_h);

        if let Some(profile) = app.profile().filter(|p| !p.curve.is_graph()) {
            if !matches!(profile.curve, fanctl_core::config::Curve::Linear) {
                self.plot_card.h = self.footer_top - 14.0 - plot_y;
                self.settings = Rect::default();
                if !profile.curve.composed() {
                    let row = if matches!(profile.curve, fanctl_core::config::Curve::Trigger { .. } | fanctl_core::config::Curve::Load { .. }) { 238. } else { 174. };
                    self.input_dd = Rect::new(left + 20.0, plot_y + row, 226.0, DROPDOWN_H);
                }
            }
            self.typed.layout(self.plot_card, &profile.curve);
            if app.cur_profile <= 2 { self.typed.extra = Rect::default(); }
            if self.settings.w == 0.0 { return; }
        }

        // The plot card: the selected point's exact numbers on top, the graph under them.
        let inner = self.plot_card.inset(14.0);
        let row_cy = inner.y + 14.0;
        let points = app.cur_points();
        self.axis = logic::temp_axis(&points);
        if let Some(selected) = app.sel_point.filter(|_| !points.is_empty() && app.profile().is_some_and(|p| p.curve.is_graph())) {
            let label = format!("Point {} of {}", selected + 1, points.len());
            let label_w = p.measure(Face::Semibold, 12.0, &label);
            self.point_label = Rect::new(inner.x, row_cy - 10.0, label_w, 20.0);
            self.point_temp = Rect::new(inner.x + label_w + 14.0, row_cy - 14.0, 70.0, 28.0);
            self.point_duty = Rect::new(self.point_temp.right() + 34.0, row_cy - 14.0, 70.0, 28.0);
            let remove_w = button::width_with_icon(p, "Remove", Kind::Subtle);
            self.remove_point = Rect::new(self.point_duty.right() + 26.0, row_cy - 14.0, remove_w, 28.0);
        }
        self.plot = Rect::new(
            inner.x + 30.0,
            inner.y + 50.0,
            (inner.w - 40.0).max(0.0),
            (inner.h - 50.0 - 22.0).max(0.0),
        );

        if app.profile().is_some_and(|p| !p.curve.is_graph()) { self.plot = Rect::default(); }

        // The settings card: the input, and the response beside it or under it.
        let inner = self.settings.inset(16.0);
        self.input_caption = Rect::new(inner.x, inner.y, 120.0, 16.0);
        let (rx, ry) = if stacked {
            self.input_dd = Rect::new(inner.x, inner.y + 22.0, 200.0, DROPDOWN_H);
            self.input_now = Rect::new(
                self.input_dd.right() + 14.0,
                self.input_dd.y,
                (inner.right() - self.input_dd.right() - 14.0).max(0.0),
                DROPDOWN_H,
            );
            (inner.x, self.input_dd.bottom() + 14.0)
        } else {
            self.input_dd = Rect::new(inner.x, inner.y + 22.0, 196.0, DROPDOWN_H);
            self.input_now = Rect::new(inner.x, self.input_dd.bottom() + 2.0, 196.0, 24.0);
            (inner.x + 196.0 + 36.0, inner.y)
        };
        self.resp_caption = Rect::new(rx, ry, 120.0, 16.0);
        // The kind of response sits at the right of the line the smallest change is on.
        let kind_w = 106.0;
        let skip_cy = if stacked { ry + 8.0 } else { ry + 108.0 };
        self.kind_dd = Rect::new(inner.right() - kind_w, skip_cy - 14.0, kind_w, 28.0);
        let Some(response) = app.cur_response() else {
            // A profile that follows its curve directly: the choice, and a line saying so.
            let note_y = if stacked { skip_cy + 26.0 } else { ry + 36.0 };
            self.resp_note = Rect::new(rx, note_y, (inner.right() - rx).max(0.0), 72.0);
            return;
        };
        let (first_cy, second_cy) = if stacked { (ry + 42.0, ry + 76.0) } else { (ry + 36.0, ry + 72.0) };
        let up = ["once it is", "\u{b0}C warmer for", "s, by at most", "% per poll"];
        let down = ["once it is", "\u{b0}C cooler for", "s, by at most", "% per poll"];
        let up_fields = sentence(p, rx + 96.0, first_cy, up);
        let down_fields = sentence(p, rx + 96.0, second_cy, down);
        self.resp_fields[..3].copy_from_slice(&up_fields);
        self.resp_fields[3..6].copy_from_slice(&down_fields);
        self.resp_labels = [Rect::new(rx, first_cy - 12.0, 96.0, 24.0), Rect::new(rx, second_cy - 12.0, 96.0, 24.0)];

        // "Skip changes smaller than [1] %" (and a second field when down differs from up).
        // Wide: left-aligned with the sentences' text; stacked: right-aligned clear of `kind_dd`.
        let skip_label_w = p.measure(Face::Ui, 12.0, "Skip changes smaller than");
        let up_sep_w = p.measure(Face::Ui, 12.0, "% up,");
        if stacked {
            if response.skip_down.is_some() {
                let tail_w = p.measure(Face::Ui, 12.0, "% down") + 18.0;
                let down_x = self.kind_dd.x - tail_w - SENTENCE_FIELD_W;
                self.resp_fields[7] = Rect::new(down_x, skip_cy - 14.0, SENTENCE_FIELD_W, 28.0);
                let up_x = down_x - 8.0 - up_sep_w - 6.0 - SENTENCE_FIELD_W;
                self.resp_fields[6] = Rect::new(up_x, skip_cy - 14.0, SENTENCE_FIELD_W, 28.0);
            } else {
                let tail_w = p.measure(Face::Ui, 12.0, "%") + 18.0;
                let up_x = self.kind_dd.x - tail_w - SENTENCE_FIELD_W;
                self.resp_fields[6] = Rect::new(up_x, skip_cy - 14.0, SENTENCE_FIELD_W, 28.0);
            }
        } else {
            let up_x = rx + 96.0 + skip_label_w + 8.0;
            self.resp_fields[6] = Rect::new(up_x, skip_cy - 14.0, SENTENCE_FIELD_W, 28.0);
            if response.skip_down.is_some() {
                let down_x = self.resp_fields[6].right() + 6.0 + up_sep_w + 8.0;
                self.resp_fields[7] = Rect::new(down_x, skip_cy - 14.0, SENTENCE_FIELD_W, 28.0);
            }
        }

        // "Skip the temperature band at the curve's ends", on its own row under the sentences.
        let check_label = "Skip the temperature band at the curve's ends";
        let check_y = if stacked { ry + 96.0 } else { ry + 128.0 };
        self.limit_check = checkbox::rect(p, Rect::new(rx, check_y, (inner.right() - rx).max(0.0), 28.0), check_label);
    }

    // ---- Sensors -----------------------------------------------------------------------------

    fn sensors(&mut self, p: &mut Painter, app: &FanApp) {
        self.tray_settings = Rect::new(self.right - 144.0, self.head.y + 14.0, 144.0, 28.0);
        let (left, right, width) = (self.left, self.right, self.width);
        self.bottom = self.footer_top;
        let top = self.content.y + 52.0;
        let history_h = ((self.footer_top - 12.0 - top) * 0.39).clamp(168.0, 248.0);
        self.history_card = Rect::new(left, top, width, history_h);
        let controls_y = top + 10.0;
        self.history_range = Rect::new(right - 130.0, controls_y, 118.0, DROPDOWN_H);
        self.history_metric = Rect::new(self.history_range.x - 108.0, controls_y, 100.0, DROPDOWN_H);
        self.history_series = Rect::new(self.history_metric.x - 108.0, controls_y, 100.0, DROPDOWN_H);
        self.history_plot = Rect::new(left + 49.0, top + 58.0, width - 103.0, history_h - 108.0);
        self.history_legend_columns = ((width - 102.0) / 154.0).floor().max(1.0) as usize;
        if app.history.series_count() > self.history_legend_columns {
            self.history_legend = Rect::new(right - 86.0, self.history_card.bottom() - 30.0, 74.0, 26.0);
        }
        let y = self.history_card.bottom() + 12.0;
        let card_h = (self.footer_top - 12.0 - y).max(0.0);
        let list_w = 288.0_f32.min(width * 0.36);
        self.list = Rect::new(left, y, list_w, card_h);
        let editor_x = left + list_w + 14.0;
        self.editor = Rect::new(editor_x, y, (right - editor_x).max(0.0), card_h);

        // The list: a caption row, as many rows as fit (the rest by scrolling), and the way
        // to add or delete a sensor together in the fixed footer.
        let inner = self.list.inset(10.0);
        let rows_top = inner.y + 26.0;
        self.list_view = (self.list.bottom() - 58.0 - rows_top).max(0.0);
        self.list_rows = Rect::new(inner.x, rows_top, inner.w, self.list_view);
        let mut rows = mdshared_ui::rows::Rows::new(SENSOR_ROW_H, self.list_view, app.edit.sensors.len());
        rows.scroll = rows.clamp_scroll(app.list_scroll);
        self.sensor_rows = rows.visible().map(|i| rows.rect(self.list_rows, i)).collect();
        self.list_scrollbar = rows.thumb(self.list_rows);
        let remove_w = button::width_with_icon(p, "Delete", Kind::Secondary);
        let y = self.list.bottom() - 44.0;
        self.remove_sensor = Rect::new(inner.right() - remove_w, y, remove_w, 30.0);
        let add_w = button::width_with_icon(p, "Add sensor", Kind::Secondary);
        self.add_sensor = Rect::new(inner.x, y, add_w.min(inner.w - remove_w - 6.0), 30.0);

        // The editor of the selected sensor: its name and live value over its fields.
        let inner = self.editor.inset(14.0);
        self.se_head = Rect::new(inner.x, inner.y, inner.w, 31.0);
        self.s_body = Rect::new(inner.x - 2.0, inner.y + 32.0, inner.w + 4.0, inner.h - 26.0);
        let mut y = self.s_body.y + 4.0;
        let field_x = inner.x + LABEL_W.min(inner.w * 0.3);
        let field_w = (inner.right() - field_x).min(260.0);
        let name_step = 34.0;
        let dd_step = DROPDOWN_H + 5.0;
        self.s_name = Rect::new(field_x, y, field_w, 30.0);
        y += name_step;
        self.s_kind = Rect::new(field_x, y, field_w, DROPDOWN_H);
        y += dd_step;
        if app.sensor_is_mix() {
            self.s_mixfn = Rect::new(field_x, y, field_w, DROPDOWN_H);
            y += dd_step;
            // Keep Add beneath the label and let the chips wrap independently.
            let mut x = field_x;
            let mut row_y = y;
            let max_row_w = (inner.right() - field_x).max(60.0);
            self.s_chips.clear();
            for chip in &app.chips {
                let chip_w = chip.width(p).min(max_row_w);
                if x > field_x && x + chip_w > inner.right() {
                    x = field_x;
                    row_y += CHIP_H + 8.0;
                }
                self.s_chips.push(Rect::new(x, row_y, chip_w, CHIP_H));
                x += chip_w + 8.0;
            }
            self.s_add_source = Rect::new(inner.x, y + 24.0, field_x - inner.x - 8.0, DROPDOWN_H);
            y = (row_y + CHIP_H).max(self.s_add_source.bottom()) + 6.0;
        } else if !app.sensor_is_board() {
            if app.dds[2].selected() != Some(4) {
                self.s_source = Rect::new(field_x, y, field_w, DROPDOWN_H);
                y += dd_step;
            }
            self.s_window = Rect::new(field_x, y, 104.0, 30.0);
            // The window's hint sits right of the field when it fits whole, and is left out
            // when it does not: a hint cut short tells nobody anything.
            let hint = "Readings newer than this are averaged";
            let hint_w = p.measure(Face::Ui, 11.5, hint);
            let hint_x = self.s_window.right() + 34.0;
            if matches!(app.dds[2].selected(), Some(0 | 1)) && hint_x + hint_w <= inner.right() - 4.0 {
                self.s_window_hint = Rect::new(hint_x, y + 4.0, hint_w, 22.0);
            }
            y += 38.0;
        }
        // What the sensor is for.
        let note = app.sensor_note();
        let note_h = p.paragraph_height_wrapped(Face::Ui, 11.5, inner.w, &note, Wrap::Words);
        self.s_note = Rect::new(inner.x, y, inner.w, note_h);

        // Keep the title pinned and let long source lists scroll within the card.
        let total = self.s_note.bottom() - self.s_body.y;
        self.s_scroll_max = (total - self.s_body.h).max(0.0);
        let offset = app.sensor_scroll.min(self.s_scroll_max);
        if self.s_scroll_max > 0.0 {
            let mut rows = mdshared_ui::rows::Rows::new(1.0, self.s_body.h, total.ceil() as usize);
            rows.scroll = offset;
            let track_area = Rect::new(self.s_body.x, self.s_body.y, self.s_body.w + 10.0, self.s_body.h);
            self.s_scrollbar = rows.thumb(track_area);
        }
        for rect in [
            &mut self.s_name, &mut self.s_kind, &mut self.s_source, &mut self.s_mixfn, &mut self.s_window,
            &mut self.s_window_hint, &mut self.s_add_source, &mut self.s_note,
        ].into_iter().chain(&mut self.s_chips) {
            rect.y -= offset;
        }
    }

    // ---- Fans --------------------------------------------------------------------------------

    fn fans(&mut self, p: &mut Painter, app: &FanApp) {
        let (left, width) = (self.left, self.width);
        self.bottom = self.footer_top;
        let cols = logic::fans_cols(left, width);
        self.f_cols = cols;
        let y = self.content.y + 52.0;
        let max_h = self.footer_top - 12.0 - y;
        // The note under the card is measured first, so the rows take only what it leaves: in
        // a small window they get shorter rather than run under it.
        let measuring = app.start_stop && app.measure.open;
        let note = if measuring { app.measure_note().0 } else if app.start_stop { super::start_stop::HELP.to_owned() } else { logic::fans_note() };
        let note_h = p.paragraph_height(Face::Ui, 12.0, width, &note) + 18.0;
        let headers = app.headers();
        if !headers.is_empty() {
            if !app.organizing {
                let offset = if app.start_stop { 104.0 } else { 346.0 };
                self.start_stop = Rect::new(self.right - offset, self.head.y + 14.0, 104.0, 28.0);
            }
            // Start / Stop: Measure, and Use measured while a measurement differs from the
            // fields. The Measure view: Measure all, which reads Stop while one runs.
            let next = self.start_stop.x - 10.0;
            if measuring {
                self.measure_all = Rect::new(next - 112.0, self.head.y + 14.0, 112.0, 28.0);
            } else if app.start_stop {
                self.measure = Rect::new(next - 96.0, self.head.y + 14.0, 96.0, 28.0);
                if !app.measured_changes().is_empty() {
                    self.use_measured = Rect::new(self.measure.x - 10.0 - 122.0, self.head.y + 14.0, 122.0, 28.0);
                }
            }
            if !app.organizing && !app.start_stop {
                self.find_fans = Rect::new(self.right - 122.0, self.head.y + 14.0, 122.0, 28.0);
            }
            if !app.start_stop {
                self.organize = Rect::new(self.right - if app.organizing {104.0} else {234.0}, self.head.y + 14.0, 104.0, 28.0);
            }
        }
        let row_space = (max_h - 52.0 - note_h).max(0.0);
        let row_h = (row_space / headers.len().max(1) as f32).floor().clamp(34.0, 52.0);
        let visible = ((row_space / row_h).floor() as usize).min(headers.len());
        let first = app.fan_scroll.min(headers.len() - visible);
        self.f_visible = first..first + visible;
        let card_h = 44.0 + row_h * visible as f32 + 8.0;
        self.f_card = Rect::new(left, y, width, card_h);
        let rows_y = y + 36.0;
        let button_w = p.measure(Face::Ui, 12.5, &logic::identify_longest()) + 22.0;
        let driven = app.driven_headers();
        let check_w = mdshared_ui::controls::checkbox::width(p, "");
        let note_x = cols.min_x + cols.min_w + 34.0;
        let note_w = super::ui::chip_w(p, &logic::pump_note());
        self.order = super::fan_order::order(&app.edit,headers.len());
        for (row, pos) in self.f_visible.clone().enumerate() {
            let i = self.order[pos];
            let row_top = rows_y + row_h * row as f32;
            let row_cy = row_top + row_h / 2.0;
            let first = pos == self.f_visible.start || app.edit.fan_group(i as u8)
                .is_none_or(|g| g.members.first() == Some(&(i as u8)));
            if measuring {
                self.c_reading[i] = Rect::new(left+16.0,row_top,width-32.0,row_h);
                // A button for every fan that can be measured once the engine is in control.
                if app.can_measure(i) && app.measure_row(i) != super::measure::Row::Waiting {
                    self.m_fan[i] = super::measure::button_rect(self, self.c_reading[i]);
                }
                continue;
            }
            if app.start_stop {
                self.thresholds[i] = super::start_stop::fields(self, row_cy);
                self.c_reading[i] = Rect::new(left+16.0,row_top,width-32.0,row_h);
                continue;
            }
            if app.organizing {
                let x = left + width * 0.29;
                let group_x = left + width * 0.51;
                let profile = left + width * 0.78;
                self.handle[i] = Rect::new(left + 12.0,row_top,x - left - 20.0,row_h);
                if app.may_group(i) {
                    self.c_group[i] = Rect::new(x,row_cy-DROPDOWN_H/2.0,group_x-x-10.0,DROPDOWN_H);
                }
                if first {
                    let mut cy = row_cy;
                    if let Some(g) = app.edit.fan_group(i as u8) {
                        let n = self.f_visible.clone().filter(|&j| g.members.contains(&(self.order[j] as u8))).count();
                        cy += row_h * (n-1) as f32 * 0.5;
                        self.swatch[i] = Rect::new(group_x,cy-14.0,26.0,28.0);
                        self.c_name[i] = Rect::new(group_x+30.0,cy-14.0,profile-group_x-40.0,28.0);
                    }
                    self.c_profile[i] = Rect::new(profile,cy-DROPDOWN_H/2.0,self.right-profile-16.0,DROPDOWN_H);
                }
                self.c_reading[i] = Rect::new(left+16.0,row_top,width-32.0,row_h);
                continue;
            }
            self.c_name[i] = Rect::new(cols.name_x, row_cy - 15.0, cols.name_w, 30.0);
            if first {
                let n = app.edit.fan_group(i as u8).map_or(1, |g|
                    self.f_visible.clone().filter(|&j| g.members.contains(&(self.order[j] as u8))).count());
                let cy = row_cy + (n-1) as f32 * row_h * 0.5 + if n > 1 { 9.0 } else { 0.0 };
                self.c_profile[i] = Rect::new(cols.prof_x, cy - DROPDOWN_H / 2.0, cols.prof_w, DROPDOWN_H);
            }
            self.c_min[i] = Rect::new(cols.min_x, row_cy - 15.0, cols.min_w, 30.0);
            self.c_tach[i] = Rect::new(cols.tach_x + (cols.tach_w - check_w) / 2.0, row_cy - 14.0, check_w, 28.0);
            self.c_reading[i] = logic::reading_rect(&cols, Rect::new(left, row_top, width, row_h));
            self.c_identify[i] =
                driven[i].then(|| logic::identify_rect(&cols, row_cy, button_w)).flatten();
            if headers[i].configured(logic::channel_of(&app.edit, i)).min_duty() > 0 {
                let free = self.c_identify[i].map_or(cols.tach_x, |r| r.x);
                if note_x + note_w < free - 8.0 {
                    self.c_pump_chip[i] = Some(Rect::new(note_x, row_cy - 10.0, note_w, 20.0));
                }
            }
        }
        self.f_note = Rect::new(left, y + card_h + 18.0, width, note_h);
    }

    // ---- the footer --------------------------------------------------------------------------

    fn footer_of(&mut self, p: &mut Painter, app: &FanApp) {
        self.footer = Rect::new(logic::RAIL, self.footer_top, self.w - logic::RAIL, logic::FOOTER);
        let cy = self.footer_top + logic::FOOTER / 2.0;
        if app.pending.is_empty() {
            self.footer_text = Rect::new(self.left + 20.0, cy - 12.0, self.width - 20.0, 24.0);
        } else {
            let apply_w = button::width(p, "Apply", Kind::Primary);
            let revert_w = button::width(p, "Revert", Kind::Secondary);
            self.apply = Rect::new(self.right - apply_w, cy - 16.0, apply_w, 32.0);
            self.revert = Rect::new(self.apply.x - 10.0 - revert_w, cy - 16.0, revert_w, 32.0);
            let text_w = (self.revert.x - 12.0 - self.left - 18.0).max(0.0);
            self.footer_text = Rect::new(self.left + 18.0, cy - 12.0, text_w, 24.0);
        }
    }

    // ---- what is where -----------------------------------------------------------------------

    /// The rectangle a target is drawn in: zero-width when it is not shown now, and `None` for
    /// a target that is hit-tested elsewhere (the caption buttons, the rail, a chip's button).
    pub fn rect_of(&self, t: T) -> Option<Rect> {
        Some(match t {
            T::Caption(_) | T::Rail | T::ImportScope | T::ImportCancel | T::ImportUse
            | T::LeaveScope | T::LeaveKeep | T::LeaveStop => return None,
            T::ChipSource(i) => self.s_chips.get(i).copied().unwrap_or_default(),
            T::Pause => self.pause,
            T::BannerAction => self.banner_action.unwrap_or_default(),
            T::FindFans => self.find_fans,
            T::OrganizeFans => self.organize,
            T::StartStop => self.start_stop,
            T::Measure => self.measure,
            T::UseMeasured => self.use_measured,
            T::MeasureAll => self.measure_all,
            T::MeasureFan(i) => self.m_fan[usize::from(i)],
            T::StartDuty(i) => self.thresholds[usize::from(i)][0],
            T::StartDuration(i) => self.thresholds[usize::from(i)][1],
            T::StopDuty(i) => self.thresholds[usize::from(i)][2],
            T::MoveFan(i) => self.handle[i as usize],
            T::GroupColor(i) => self.swatch[i as usize],
            T::FanGroup(i) => self.c_group[i as usize],
            T::SetupPrimary => self.setup.primary,
            T::SetupNo => self.setup.no,
            T::SetupCancel => self.setup.cancel,
            T::SetupName => self.setup.name,
            T::SetupProfile => self.setup.profile,
            T::SetupTach => self.setup.tach,
            T::SetupCaseFan => self.setup.case_fan,
            T::Tune(_) | T::TuneFans(_) | T::ConfigList | T::ConfigName | T::ConfigNew | T::ConfigRename | T::ConfigDelete
            | T::ConfigSwitch | T::ConfigConfirm | T::ConfigDiscard | T::ConfigCancel => self.configurations.rect_of(t),
            T::FanRow(i) => self.fan_rows.get(i).copied().unwrap_or_default(),
            T::Profile(i) => self.segs.get(i).copied().unwrap_or_default(),
            T::ProfilePicker => self.profile_picker,
            T::CurveName => self.curve_name,
            T::CurveValue(i) => self.typed.values[i],
            T::CurveFirst => self.typed.first,
            T::CurveSecond => self.typed.second,
            T::CurveOperation => self.typed.operation,
            T::CurveExtra => self.typed.extra,
            T::AddCurve => self.add_curve,
            T::DuplicateCurve => self.duplicate_curve,
            T::DeleteCurve => self.delete_curve,
            T::Graph => self.plot,
            T::PointTemp => self.point_temp,
            T::PointDuty => self.point_duty,
            T::RemovePoint => self.remove_point,
            T::InputDd => self.input_dd,
            T::ResponseKind => self.kind_dd,
            T::DevUp => self.resp_fields[0],
            T::DelayUp => self.resp_fields[1],
            T::StepUp => self.resp_fields[2],
            T::DevDown => self.resp_fields[3],
            T::DelayDown => self.resp_fields[4],
            T::StepDown => self.resp_fields[5],
            T::SkipUp => self.resp_fields[6],
            T::SkipDown => self.resp_fields[7],
            T::LimitCheck => self.limit_check,
            T::NvidiaFans => self.nvidia,
            T::SensorRow(i) => self.sensor_rows.get(i).copied().unwrap_or_default(),
            T::HistorySeries => self.history_series,
            T::HistoryMetric => self.history_metric,
            T::HistoryRange => self.history_range,
            T::HistoryLegend => self.history_legend,
            T::TraySettings => self.tray_settings,
            T::AddSensor => self.add_sensor,
            T::RemoveSensor => self.remove_sensor,
            T::SensorName => self.s_name,
            T::SensorKind => self.s_kind,
            T::SensorSource => self.s_source,
            T::MixFn => self.s_mixfn,
            T::SensorWindow => self.s_window,
            T::AddSource => self.s_add_source,
            T::ChanName(i) => self.c_name[usize::from(i)],
            T::ChanProfile(i) => self.c_profile[usize::from(i)],
            T::ChanMin(i) => self.c_min[usize::from(i)],
            T::NoTach(i) => self.c_tach[usize::from(i)],
            T::Identify(i) => self.c_identify[usize::from(i)].unwrap_or_default(),
            T::Backdrop(_) | T::SignIn(_) | T::SignInSeconds | T::SetSignIn | T::StartEngineOnOpen | T::AutoUpdates | T::CheckUpdates | T::InstallUpdate
            | T::InstallPawnIo | T::Import | T::Repository | T::LogsFolder | T::ConfigFolder => {
                return self.window_settings.rect(t);
            }
            T::Apply => self.apply,
            T::Revert => self.revert,
        })
    }

    /// The rectangles to draw again when the pointer arrives at or leaves `t`.
    pub fn hover_rects(&self, t: T) -> Vec<Rect> {
        match t {
            T::Rail => vec![self.rail_rows.iter().copied().reduce(logic::union).unwrap_or_default()],
            T::FanRow(i) => self.fan_rows.get(i).map(|r| vec![r.inset(-4.0)]).unwrap_or_default(),
            _ => self.rect_of(t).map(|r| vec![r.inset(-4.0)]).unwrap_or_default(),
        }
    }
}

/// Where the three number fields of a response sentence are: the words before each are
/// measured, and each field follows its words by 8 px and the next words by 8 more.
fn sentence(p: &mut Painter, x: f32, cy: f32, texts: [&str; 4]) -> [Rect; 3] {
    let mut fields = [Rect::default(); 3];
    let mut x = x;
    for (k, text) in texts[..3].iter().enumerate() {
        x += p.measure(Face::Ui, 12.5, text) + 8.0;
        fields[k] = Rect::new(x, cy - 14.0, SENTENCE_FIELD_W, 28.0);
        x += SENTENCE_FIELD_W + 8.0;
    }
    fields
}

/// The header's pause button label: shorter in a narrow window so the board name keeps room,
/// and while the engine is still starting, when there is no control to pause yet.
pub fn pause_label(pausing: bool, short: bool) -> &'static str {
    if pausing {
        "Pausing\u{2026}"
    } else if short {
        "Pause"
    } else {
        "Pause control"
    }
}

/// The glyph a status chip of `tone` leads with.
pub fn tone_glyph(tone: StatusTone) -> &'static str {
    use mdshared_ui::glyph;
    match tone {
        StatusTone::Success => glyph::CHECK,
        StatusTone::Warning | StatusTone::Error => glyph::WARN,
        _ => glyph::CLOCK,
    }
}

/// The InfoBar a banner is drawn with: its action beside the text when that fits, and no close
/// button (the bar goes when what it reports does).
pub fn infobar(bar: &logic::Banner) -> mdshared_ui::infobar::InfoBar {
    use mdshared_ui::infobar::InfoBar;
    let mut shown = InfoBar::new(bar.severity, bar.title.clone(), bar.message.clone())
        .inline_actions(true)
        .closable(false);
    if let Some(action) = &bar.action {
        shown = shown.action_with(logic::BANNER_ACTION, action.label.clone(), action.what.kind());
    }
    shown
}
