//! The Sensors page's history controls, chart and hover readout.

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
        }
    }
}

impl Chart {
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
        if plot.dirty || plot.palette != pal || plot.scale != p.scale || plot.high_contrast != high_contrast {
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
        let age =
            (((rect.right() - x) / rect.w).clamp(0.0, 1.0) * (seconds - 1) as f32).round() as usize;
        let x = rect.right() - rect.w * age as f32 / (seconds - 1) as f32;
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
        let value = chart.data.value(index, age, rpm);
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

/// The plot layer is rasterized once per new reading or control/size change. Hover only blits
/// the bitmap and updates the cursor/legend. Its cache is bounded by the plot's on-screen size.
struct Plot {
    bitmap: Bitmap,
    scale: f32,
    palette: Palette,
    high_contrast: bool,
    dirty: bool,
    temp: Option<Axis>,
    fan: Option<Axis>,
    has_points: bool,
}

#[derive(Clone, Copy)]
struct Axis {
    low: f32,
    high: f32,
}

impl Axis {
    fn y(self, value: f32, height: f32) -> f32 {
        (1.0 - ((value - self.low) / (self.high - self.low)).clamp(0.0, 1.0)) * (height - 1.0)
    }
}

impl Plot {
    fn new(width: u32, height: u32, scale: f32, palette: Palette) -> Self {
        Self {
            bitmap: Bitmap::new(width, height),
            scale,
            palette,
            high_contrast: false,
            dirty: true,
            temp: None,
            fan: None,
            has_points: false,
        }
    }

    fn update(&mut self, chart: &Chart, p: &mut Painter, high_contrast: bool) {
        let seconds = chart.minutes * 60;
        let available = chart.data.len().min(seconds);
        let mut temp = (f32::INFINITY, f32::NEG_INFINITY);
        let mut fan_max = f32::NEG_INFINITY;
        let mut has_temp = false;
        let mut has_fan = false;
        for (index, _) in chart.series() {
            has_temp |= index < SENSORS;
            has_fan |= index >= SENSORS;
            for age in 0..available {
                let v = chart.data.value(index, age, chart.rpm);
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
        let stride = (seconds as f32 / w).ceil().max(1.0) as usize;
        for (index, _) in chart.series() {
            let axis = if index < SENSORS {
                self.temp.unwrap()
            } else {
                self.fan.unwrap()
            };
            let path = trace(
                available,
                stride,
                |age| chart.data.value(index, age, chart.rpm),
                |age, value| {
                    (
                        (w - 1.0) * (1.0 - age as f32 / (seconds - 1) as f32),
                        axis.y(value, h),
                    )
                },
            );
            let (ink, dash) = series_style(&colors, index, high_contrast);
            draw_line(&mut layer, &path, ink, dash);
        }
    }
}

/// Keeps the first, minimum, maximum and last points per pixel bucket, in time order.
/// Unavailable values always split a stroke, even if the gap is shorter than one pixel.
fn trace(
    available: usize,
    stride: usize,
    mut value: impl FnMut(usize) -> f32,
    point: impl Fn(usize, f32) -> (f32, f32),
) -> Path {
    let mut path = Path::new();
    let mut age = available.checked_sub(1);
    while let Some(at) = age {
        let first = value(at);
        if !first.is_finite() {
            age = at.checked_sub(1);
            continue;
        }
        let (x, y) = point(at, first);
        path = path.move_to(x, y).line_to(x + 0.5, y);
        let mut last_age = at;
        age = at.checked_sub(1);
        while let Some(start) = age {
            let v = value(start);
            if !v.is_finite() {
                break;
            }
            let mut extrema = [(start, v); 2];
            let mut last = (start, v);
            age = start.checked_sub(1);
            while let Some(next) = age.filter(|age| age / stride == start / stride) {
                let v = value(next);
                if !v.is_finite() {
                    break;
                }
                if v < extrema[0].1 {
                    extrema[0] = (next, v);
                }
                if v > extrema[1].1 {
                    extrema[1] = (next, v);
                }
                last = (next, v);
                age = next.checked_sub(1);
            }
            let mut points = [(start, v), extrema[0], extrema[1], last];
            points.sort_unstable_by_key(|(age, _)| std::cmp::Reverse(*age));
            for (age, value) in points {
                if age != last_age {
                    let (x, y) = point(age, value);
                    path = path.line_to(x, y);
                    last_age = age;
                }
            }
        }
    }
    path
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
    (if high_contrast { pal.text } else { colors[id % colors.len()] }, id % 4)
}

#[test]
fn default_history_traces_are_distinct_in_high_contrast() {
    let pal = ui::palette(true, true);
    let styles = [0, 1, SENSORS].map(|i| series_style(&pal, i, true));
    assert!(styles.iter().all(|(color, _)| *color == pal.text));
    assert_eq!(styles.map(|(_, dash)| dash), [0, 1, 2]);
}
