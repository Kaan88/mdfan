//! The Sensors page's history controls, chart and hover readout.

use std::time::{Duration, Instant};
use mdshared_ui::live_chart::{self, Scroll};
use fanctl_core::history::SECONDS;
use std::collections::BTreeSet;

use fanctl_core::history::{History, RAW_SENSORS, SENSORS, SERIES};
use mdshared_text::Bitmap;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::menu_button::{self, MenuButton};
use mdshared_ui::dropdown::{InputOutcome, draw_dropdown};
use mdshared_ui::gfx::{Face, Painter, Path, Rect, Rgb, rgb};
use mdshared_ui::host::{Cx, Event};
use mdshared_ui::menu::{Item, Menu};
use mdshared_ui::theme::Palette;

use super::{FanApp, Layout, Message, T, ui};

pub(super) const RANGES: [(usize, &str); 4] = [
    (5, "5 minutes"),
    (15, "15 minutes"),
    (30, "30 minutes"),
    (60, "60 minutes"),
];

pub(super) struct Chart {
    pub data: History,
    raw: [bool; RAW_SENSORS],
    custom: BTreeSet<String>,
    fans: u16,
    pub rpm: bool,
    pub minutes: usize,
    pub hover: Option<f32>,
    pub legend_page: usize,
    pub button: MenuButton,
    pub menu: Option<Menu<usize>>,
    plot: Option<Plot>,
    scroll: Option<Scroll>,
    spark: Option<Scroll>,
    offset: f64,
    pub spark_offset: f64,
    outgoing: [f32; SERIES],
}

impl Default for Chart {
    fn default() -> Self {
        Self {
            data: History::default(),
            raw: [true; RAW_SENSORS],
            custom: BTreeSet::new(),
            fans: 1,
            rpm: false,
            minutes: 5,
            hover: None,
            legend_page: 0,
            button: MenuButton::new("Series", Kind::Secondary),
            menu: None,
            plot: None,
            scroll: None,
            spark: None,
            offset: 0.,
            spark_offset: 0.,
            outgoing: [f32::NAN; SERIES],
        }
    }
}

impl Chart {
    pub fn frame(&mut self, now: Instant, reduced: bool, spacing: f64) -> Option<Instant> {
        fn advance(scroll: &mut Option<Scroll>, now: Instant, reduced: bool) -> f64 {
            let offset = scroll.map_or(0., |s| s.offset(now, reduced));
            if offset == 0. { *scroll = None; }
            offset
        }
        self.spark_offset = advance(&mut self.spark, now, reduced);
        self.offset = advance(&mut self.scroll, now, reduced);
        [self.spark, self.scroll].into_iter().flatten()
            .filter_map(|s| s.next_frame(now, spacing, reduced)).min()
    }

    pub fn sample(&mut self, now: Instant, continuous: bool, history_advanced: bool) {
        // Settle before the next one-second poll. Backfills and resets snap into place.
        let movement = Scroll::new(now, Duration::from_millis(750), 1.);
        self.spark = if continuous { movement } else { None };
        self.scroll = if history_advanced && self.series_count() > 0 { movement } else { None };
    }

    pub fn reset_motion(&mut self) {
        self.scroll = None;
        self.spark = None;
        self.offset = 0.;
        self.spark_offset = 0.;
    }

    pub fn capture_edge(&mut self) {
        // Only the full hour overwrites the outgoing column in the reader's ring.
        self.outgoing = std::array::from_fn(|i| self.data.value(i, SECONDS - 1, self.rpm));
    }

    fn reading(&self, index: usize, age: usize) -> f32 {
        if age == SECONDS && self.offset > 0. { self.outgoing[index] }
        else { self.data.value(index, age, self.rpm) }
    }

    fn selected(&self, index: usize, name: &str) -> bool {
        match index {
            0..RAW_SENSORS => self.raw[index],
            RAW_SENSORS..SENSORS => self.custom.contains(name),
            _ => self.fans & (1 << (index - SENSORS)) != 0,
        }
    }

    fn series(&self) -> impl Iterator<Item = (usize, &str)> {
        self.data.names().into_iter().flat_map(|names| {
            (0..SERIES).filter_map(|index| {
                let name = names.get(index);
                (!name.is_empty() && self.selected(index, name)).then_some((index, name))
            })
        })
    }

    pub fn series_count(&self) -> usize {
        self.series().count()
    }

    fn toggle(&mut self, index: usize) {
        match index {
            0..RAW_SENSORS => self.raw[index] = !self.raw[index],
            RAW_SENSORS..SENSORS => {
                let Some(name) = self.data.names().map(|names| names.get(index)) else {
                    return;
                };
                if !self.custom.remove(name) {
                    self.custom.insert(name.to_owned());
                }
            }
            _ => self.fans ^= 1 << (index - SENSORS),
        }
        self.invalidate();
    }

    pub fn invalidate(&mut self) {
        if let Some(plot) = &mut self.plot {
            plot.dirty = true;
        }
    }

    pub fn cancel_press(&mut self) {
        self.button = MenuButton::new("Series", Kind::Secondary);
        self.menu = None;
        self.hover = None;
    }

    fn render_plot(&mut self, p: &mut Painter, rect: Rect, pal: Palette, high_contrast: bool) -> Option<&Plot> {
        let (x, y, right, bottom) = p.dev_rect(rect);
        if x >= right || y >= bottom || self.data.is_empty() || self.series_count() == 0 {
            return None;
        }
        let (w, h) = ((right - x) as u32, (bottom - y) as u32);
        let mut plot = self
            .plot
            .take()
            .filter(|plot| plot.bitmap.width == w && plot.bitmap.height == h)
            .unwrap_or_else(|| Plot::new(w, h, p.scale, pal));
        if plot.offset != self.offset || plot.dirty || plot.palette != pal || plot.scale != p.scale || plot.high_contrast != high_contrast {
            plot.offset = self.offset;
            plot.high_contrast = high_contrast;
            plot.palette = pal;
            plot.scale = p.scale;
            plot.update(self, p, high_contrast);
            plot.dirty = false;
        }
        p.blit(&plot.bitmap, 0, h as i32, x, y);
        Some(self.plot.insert(plot))
    }
}

pub(super) fn series_event(
    app: &mut FanApp,
    cx: &mut Cx<'_, Message>,
    l: &Layout,
    event: &Event,
) -> bool {
    let chart = &mut app.history;
    if chart.data.names().is_none() && chart.menu.is_none() {
        return false;
    }
    let selection = (&chart.raw, &chart.custom, chart.fans);
    let names = chart.data.names();
    let focused = app.focus.is_focused(T::HistorySeries);
    let was_open = chart.menu.is_some();
    let outcome = chart.button.input_event(
        cx,
        l.history_series,
        &mut chart.menu,
        || {
            let mut items = Vec::new();
            if let Some(names) = names {
                for (start, end, title) in [(0, SENSORS, "Temperatures"), (SENSORS, SERIES, "Fans")]
                {
                    items.push(Item::new(SERIES, title).heading());
                    for index in start..end {
                        let name = names.get(index);
                        if name.is_empty() {
                            continue;
                        }
                        let checked = match index {
                            0..RAW_SENSORS => selection.0[index],
                            RAW_SENSORS..SENSORS => selection.1.contains(name),
                            _ => selection.2 & (1 << (index - SENSORS)) != 0,
                        };
                        items.push(Item::new(index, name).multi_check(checked));
                    }
                }
            }
            Menu::new_marked(items, 0.0, 0.0, false).min_width(190.0)
        },
        focused,
        event,
    );
    if was_open && chart.menu.is_none() && outcome.taken() {
        cx.forget_click();
    }
    if chart.menu.is_some() && chart.hover.take().is_some() {
        cx.request_redraw(l.history_card);
    }
    match outcome {
        InputOutcome::Focus => app.set_focus(cx, Some(T::HistorySeries)),
        InputOutcome::Chosen(index) => {
            chart.toggle(index);
            cx.request_redraw(l.history_card);
        }
        _ => {}
    }
    outcome.taken()
}

pub(super) fn draw(app: &mut FanApp, p: &mut Painter, l: &Layout, window_focused: bool) {
    let pal = app.pal;
    let r = l.history_card;
    let (x0, y0, x1, y1) = p.dev_rect(r);
    let clip = p.clip(r);
    if x0 >= clip.2 || x1 <= clip.0 || y0 >= clip.3 || y1 <= clip.1 {
        p.restore(clip);
        return;
    }

    ui::card(p, &pal, r);
    p.text(
        Face::Semibold,
        15.0,
        r.x + 14.0,
        l.history_series.cy(),
        "History",
        pal.text,
        78.0,
    );
    let mut look = app.button_look(T::HistorySeries, l, window_focused);
    look.open = app.history.menu.is_some();
    menu_button::draw(p, &pal, l.history_series, "Series", Kind::Secondary, look);
    for (target, rect) in [
        (T::HistoryMetric, l.history_metric),
        (T::HistoryRange, l.history_range),
    ] {
        let look = app.dropdown_look(target, rect, window_focused, false);
        draw_dropdown(p, &pal, rect, &app.dds[target.dd_slot().unwrap()], look);
    }

    let state = if app.history.data.is_empty() {
        Some(if app.view.reading() {
            "Engine history is unavailable"
        } else if app.view.alive() {
            "Engine readings are unavailable"
        } else {
            "Engine is not running. History is unavailable."
        })
    } else if app.history.series_count() == 0 {
        Some("Choose a series to plot")
    } else {
        None
    };
    if let Some(state) = state {
        p.text_center(Face::Ui, 13.0, l.history_plot, state, pal.muted);
    } else {
        draw_plot(app, p, l, window_focused);
    }
    p.restore(clip);
}

fn draw_plot(app: &mut FanApp, p: &mut Painter, l: &Layout, window_focused: bool) {
    let pal = app.pal;
    let chart = &mut app.history;
    let rect = l.history_plot;
    let hover = chart.hover;
    let seconds = chart.minutes * 60;
    let rpm = chart.rpm;
    let Some(plot) = chart.render_plot(p, rect, pal, app.high_contrast) else {
        return;
    };
    for (scale, fan) in [(plot.temp, false), (plot.fan, true)] {
        if let Some(scale) = scale {
            let unit = if !fan {
                "°C"
            } else if rpm {
                "RPM"
            } else {
                "%"
            };
            let x = if fan {
                rect.right() + 7.0
            } else {
                rect.x - 7.0
            };
            for i in 0..=4 {
                let f = i as f32 / 4.0;
                let value = format!("{:.0}", scale.low + (scale.high - scale.low) * f);
                let y = rect.bottom() - rect.h * f;
                if fan {
                    p.text(Face::Ui, 10.5, x, y, &value, pal.muted, 44.0);
                } else {
                    p.text_right(Face::Ui, 10.5, x, y, &value, pal.muted);
                }
            }
            if fan {
                p.text(
                    Face::Semibold,
                    10.5,
                    x,
                    rect.y - 13.0,
                    unit,
                    pal.muted,
                    44.0,
                );
            } else {
                p.text_right(Face::Semibold, 10.5, x, rect.y - 13.0, unit, pal.muted);
            }
        }
    }
    if !plot.has_points {
        p.text_center(Face::Ui, 12.0, rect, "No readings in this range", pal.muted);
    }

    let label_y = rect.bottom() + 13.0;
    p.text(
        Face::Ui,
        10.5,
        rect.x,
        label_y,
        &format!("{0}m ago", chart.minutes),
        pal.muted,
        80.0,
    );
    p.text_right(Face::Ui, 10.5, rect.right(), label_y, "Now", pal.muted);
    let age = hover.map_or(0, |x| {
        let (age, x) = cursor(geometry(rect, seconds, chart.offset, Axis {low:0., high:1.}), x);
        p.fill(Rect::new(x, rect.y, 1.0, rect.h), pal.muted);
        let label = if age == 0 {
            "Now".to_owned()
        } else {
            format!("{}m {:02}s ago", age / 60, age % 60)
        };
        p.text(
            Face::Ui,
            11.5,
            l.history_card.x + 96.0,
            l.history_series.cy(),
            &label,
            pal.muted,
            138.0,
        );
        age
    });

    let columns = l.history_legend_columns;
    let pages = chart.series_count().div_ceil(columns).max(1);
    let page = chart.legend_page.min(pages - 1);
    let count = chart.series_count().min(columns);
    let left = l.history_card.x + 14.0;
    let width = if pages > 1 {
        l.history_legend.x - left - 6.0
    } else {
        l.history_card.w - 28.0
    };
    let slot = width / count as f32;
    let y = l.history_card.bottom() - 17.0;
    for (column, (index, name)) in chart
        .series()
        .skip(page * columns)
        .take(columns)
        .enumerate()
    {
        let x = left + column as f32 * slot;
        let (ink, dash) = series_style(&pal, index, app.high_contrast);
        draw_line(
            p,
            &Path::new().move_to(x, y).line_to(x + 14.0, y),
            ink,
            dash,
        );
        let value = chart.reading(index, age);
        let value = if !value.is_finite() {
            "—".to_owned()
        } else if index < SENSORS {
            format!("{value:.1} °C")
        } else if rpm {
            format!("{value:.0} RPM")
        } else {
            format!("{value:.0}%")
        };
        let value_w = p.measure(Face::Ui, 11.0, &value);
        p.text(
            Face::Ui,
            11.5,
            x + 20.0,
            y,
            name,
            pal.text,
            (slot - value_w - 34.0).max(8.0),
        );
        p.text_right(Face::Ui, 11.0, x + slot - 9.0, y, &value, pal.muted);
    }
    if pages > 1 {
        button::draw(
            p,
            &pal,
            l.history_legend,
            &format!("{} / {pages} ›", page + 1),
            Kind::Subtle,
            app.button_look(T::HistoryLegend, l, window_focused),
        );
    }
}

/// The plot layer is rasterized per scroll frame, reading or control/size change. Hover only blits
/// the bitmap and updates the cursor/legend. Its cache is bounded by the plot's on-screen size.
struct Plot {
    bitmap: Bitmap,
    scale: f32,
    palette: Palette,
    high_contrast: bool,
    dirty: bool,
    offset: f64,
    temp: Option<Axis>,
    fan: Option<Axis>,
    has_points: bool,
}

#[derive(Clone, Copy)]
struct Axis {
    low: f32,
    high: f32,
}

fn geometry(area: Rect, seconds: usize, offset: f64, axis: Axis) -> live_chart::Plot {
    live_chart::Plot {
        area, intervals: seconds - 1, offset,
        min: axis.low.into(), max: axis.high.into(),
    }
}

fn cursor(plot: live_chart::Plot, x: f32) -> (usize, f32) {
    let r = plot.area;
    let age = (f64::from(((r.right() - x) / r.w).clamp(0., 1.)) * plot.intervals as f64
        + plot.offset).round() as usize;
    let (x, _) = plot.point(age, plot.min).unwrap();
    (age, x.clamp(r.x, r.right()))
}

impl Plot {
    fn new(width: u32, height: u32, scale: f32, palette: Palette) -> Self {
        Self {
            bitmap: Bitmap::new(width, height),
            scale,
            palette,
            high_contrast: false,
            dirty: true,
            offset: 0.,
            temp: None,
            fan: None,
            has_points: false,
        }
    }

    fn update(&mut self, chart: &Chart, p: &mut Painter, high_contrast: bool) {
        let seconds = chart.minutes * 60;
        let available = if chart.offset > 0. && seconds == SECONDS && chart.data.len() == SECONDS {
            SECONDS + 1
        } else {
            chart.data.len().min(seconds + usize::from(chart.offset > 0.))
        };
        let mut temp = (f32::INFINITY, f32::NEG_INFINITY);
        let mut fan_max = f32::NEG_INFINITY;
        let mut has_temp = false;
        let mut has_fan = false;
        for (index, _) in chart.series() {
            has_temp |= index < SENSORS;
            has_fan |= index >= SENSORS;
            for age in 0..available {
                let v = chart.reading(index, age);
                if v.is_finite() {
                    if index < SENSORS {
                        temp = (temp.0.min(v), temp.1.max(v));
                    } else {
                        fan_max = fan_max.max(v);
                    }
                }
            }
        }
        self.has_points = temp.0.is_finite() || fan_max.is_finite();
        self.temp = has_temp.then(|| {
            let (low, high) = if temp.0.is_finite() {
                temp
            } else {
                (20.0, 100.0)
            };
            let low = (low / 10.0).floor() * 10.0;
            let step = ((high - low) / 20.0).ceil().max(1.0) * 5.0;
            Axis {
                low,
                high: low + step * 4.0,
            }
        });
        self.fan = has_fan.then(|| Axis {
            low: 0.0,
            high: if chart.rpm {
                (fan_max / 1000.0).ceil().max(1.0) * 1000.0
            } else {
                100.0
            },
        });

        let (w, h) = (
            self.bitmap.width as f32 / p.scale,
            self.bitmap.height as f32 / p.scale,
        );
        let mut layer = Painter::new(&mut self.bitmap, &mut *p.gfx, p.scale);
        let colors = self.palette;
        layer.fill(Rect::new(0.0, 0.0, w, h), colors.field);
        for i in 0..=4 {
            let f = i as f32 / 4.0;
            layer.fill(Rect::new(0.0, (h - 1.0) * f, w, 1.0), colors.line);
            layer.fill(Rect::new((w - 1.0) * f, 0.0, 1.0, h), colors.line);
        }
        let bounds = Rect::new(0., 0., w, h);
        let mut values = Vec::with_capacity(available);
        for (index, _) in chart.series() {
            let axis = if index < SENSORS { self.temp.unwrap() } else { self.fan.unwrap() };
            let plot = geometry(bounds, seconds, chart.offset, axis);
            values.clear();
            values.extend((0..available).rev().map(|age| f64::from(chart.reading(index, age))));
            let (ink, dash) = series_style(&colors, index, high_contrast);
            if dash == 0 {
                live_chart::draw_line(&mut layer, bounds, plot, &values, 1.45, ink);
            } else {
                // The shared stroke is solid. Keep accessible patterns on the same geometry.
                let mut path = Path::new();
                let mut open = false;
                for (i, &value) in values.iter().enumerate() {
                    if let Some((x, y)) = plot.point(available - 1 - i, value) {
                        path = if open { path.line_to(x, y) } else {
                            path.move_to(x, y).line_to(x + 0.5, y)
                        };
                        open = true;
                    } else {
                        open = false;
                    }
                }
                draw_line(&mut layer, &path, ink, dash);
            }
        }
    }
}

fn draw_line(p: &mut Painter, path: &Path, ink: Rgb, dash: usize) {
    if dash == 0 {
        p.stroke_path(path, 1.45, ink, 1.0);
    } else {
        p.stroke_path_dashed(
            path,
            1.45,
            2.0 + 2.0 * dash as f32,
            2.0 + dash as f32,
            ink,
            1.0,
        );
    }
}

fn series_style(pal: &Palette, index: usize, high_contrast: bool) -> (Rgb, usize) {
    let colors = if pal.dark {
        [
            pal.accent,
            rgb(0xffae77),
            rgb(0xc8aafd),
            rgb(0x80b3ff),
            rgb(0xf98fc0),
            rgb(0xb4d46a),
            rgb(0xffce5d),
            rgb(0x68dcae),
            rgb(0xf98182),
            rgb(0x9cbbcc),
            rgb(0xe5a3cd),
            rgb(0xb8abff),
        ]
    } else {
        [
            pal.accent,
            rgb(0xb6480c),
            rgb(0x7142bd),
            rgb(0x2e63b5),
            rgb(0xb13570),
            rgb(0x5f720d),
            rgb(0x926500),
            rgb(0x217651),
            rgb(0xbc3948),
            rgb(0x436f81),
            rgb(0x8b487f),
            rgb(0x5157a8),
        ]
    };
    // Give the first fan a third hue when CPU and GPU are selected.
    let id = match index {
        SENSORS => 2,
        2 => SENSORS,
        _ => index,
    };
    (if high_contrast { pal.text } else { colors[id % colors.len()] }, if high_contrast || id >= colors.len() { id % 4 } else { 0 })
}

#[test]
fn default_history_traces_are_distinct_in_high_contrast() {
    let pal = ui::palette(true, true);
    let styles = [0, 1, SENSORS].map(|i| series_style(&pal, i, true));
    assert!(styles.iter().all(|(color, _)| *color == pal.text));
    assert_eq!(styles.map(|(_, dash)| dash), [0, 1, 2]);
}

#[test]
fn scrolling_cursor_tracks_samples_gaps_and_the_outgoing_edge() {
    use fanctl_core::history::{HistoryBlock, Names, Sample};
    let block = HistoryBlock::boxed();
    block.reset(1, &Names::new(["CPU"], ["Fan"]));
    let mut chart = Chart::default();
    let mut first = Sample::MISSING;
    first.set_sensor(0, Some(42.));
    block.push(0, first, None, false);
    block.push(SECONDS as u32 - 1, Sample::MISSING, None, false);
    assert!(block.read(1, &mut chart.data));
    chart.capture_edge();
    let mut last = Sample::MISSING;
    last.set_sensor(0, Some(0.));
    block.push(SECONDS as u32, last, None, false);
    assert!(block.read(1, &mut chart.data));
    let now = Instant::now();
    chart.sample(now, true, true);
    let halfway = now + Duration::from_millis(375);
    assert!(chart.frame(halfway, false, 3.).unwrap() > halfway);
    let plot = geometry(Rect::new(10., 0., 3599., 100.), SECONDS, chart.offset, Axis { low: 0., high: 100. });
    assert_eq!(cursor(plot, 10.).0, SECONDS);
    assert_eq!(chart.reading(0, SECONDS), 42.);
    assert_eq!(cursor(plot, 3608.5), (1, 3608.5));
    assert!(chart.reading(0, 1).is_nan());
    assert_eq!(chart.frame(now + Duration::from_secs(1), false, 3.), None);
    assert_eq!(chart.reading(0, 0), 0.);
    assert!(chart.reading(0, SECONDS).is_nan());
}

#[test]
fn reduced_motion_and_poll_gaps_settle_without_a_timer() {
    let mut chart = Chart::default();
    let now = Instant::now();
    chart.sample(now, true, false);
    assert_eq!(chart.frame(now, true, 4.), None);
    assert_eq!(chart.spark_offset, 0.);
    chart.sample(now, false, false);
    assert_eq!(chart.frame(now, false, 4.), None);
}
