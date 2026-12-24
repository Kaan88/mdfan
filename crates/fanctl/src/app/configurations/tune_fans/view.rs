//! The three screens of Tune fans: what to run, the run, and what it gives.

use fanctl_core::cooling_map::{LoadMap, TOLERANCE_C};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::controls::checkbox::{self, State as Check};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb};
use mdshared_ui::scroll;

use super::super::{ConfigLayout, Layout, T, ui};
use super::{Active, FanApp, FansAction, LOADS, Results, State, TuneFans, about, load_seconds};
use crate::logic;

/// The height of the first two screens. It fits the smallest window.
const HEIGHT: f32 = 478.0;
/// The buttons along the bottom, from the card's bottom edge.
const FOOT: f32 = 48.0;
/// The setup screen's rows, from the card's top edge.
const LOADS_TOP: f32 = 98.0;
const LOAD_ROW: f32 = 30.0;
const LIMIT_CY: f32 = 247.0;
const NOTE_TOP: f32 = 312.0;
/// Where the text beside a load's name starts.
const TEXT_X: f32 = 136.0;
const STATUS_W: f32 = 96.0;
/// The results: the Save buttons, and where the scrolled part starts under them.
const SAVE_TOP: f32 = 44.0;
const SCROLL_TOP: f32 = 88.0;
const COLUMN_GAP: f32 = 14.0;

fn fans(app: &FanApp) -> &TuneFans {
    &app.configurations.as_ref().unwrap().fans
}

/// The left edge and width of preset `i`'s column.
fn column(x: f32, w: f32, i: usize) -> (f32, f32) {
    (x + (w + COLUMN_GAP) * i as f32 / 3.0, (w - 2.0 * COLUMN_GAP) / 3.0)
}

pub(in crate::app::configurations) fn layout(view: &mut ConfigLayout, p: &mut Painter, l: &Layout, app: &FanApp) {
    let fans = fans(app);
    let room = (l.content.bottom() - logic::PAD - view.body.y).max(300.0);
    let results = fans.results.as_ref().filter(|_| fans.active.is_none());
    view.body.h = if results.is_some() { room } else { room.min(HEIGHT) };
    let (x, y, w) = (view.body.x + 20.0, view.body.y, view.body.w - 40.0);
    let (r, foot) = (x + w, view.body.bottom() - FOOT);
    let back = Rect::new(x, foot, 76.0, 32.0);

    if fans.active.is_some() {
        view.set(T::ConfigCancel, back);
        view.set(T::TuneFans(FansAction::Stop), Rect::new(r - 96.0, foot, 96.0, 32.0));
        return;
    }
    if let Some(results) = results {
        let mut top = y + 16.0;
        if let Ok(presets) = &results.presets {
            for i in 0..presets.len().min(results.saved.len()) {
                let (left, width) = column(x, w, i);
                view.set(T::TuneFans(FansAction::Save(i)), Rect::new(left, y + SAVE_TOP, width, 30.0));
            }
            top = y + SCROLL_TOP;
        }
        view.set(T::ConfigCancel, back);
        // The scrollbar runs in the card's margin.
        view.scroll_view = Rect::new(x, top, w + 14.0, (foot - 10.0 - top).max(40.0));
        let height = draw_results(app, results, p, (x, 0.0, w), false);
        view.scroll_max = (height - view.scroll_view.h).max(0.0);
        return;
    }
    for (row, i) in (1..LOADS.len()).enumerate() {
        let line = Rect::new(x, y + LOADS_TOP + LOAD_ROW * row as f32 + 1.0, TEXT_X - 8.0, 28.0);
        view.set(T::TuneFans(FansAction::Load(i)), checkbox::rect(p, line, LOADS[i]));
    }
    view.set(T::TuneFans(FansAction::Less), Rect::new(r - 150.0, y + LIMIT_CY - 15.0, 30.0, 30.0));
    view.set(T::TuneFans(FansAction::More), Rect::new(r - 30.0, y + LIMIT_CY - 15.0, 30.0, 30.0));
    if app.unmeasured() > 0 {
        view.set(T::TuneFans(FansAction::Measure), Rect::new(r - 122.0, y + NOTE_TOP, 122.0, 30.0));
    }
    view.set(T::ConfigCancel, back);
    if !fans.maps.loads().is_empty() {
        view.set(T::TuneFans(FansAction::Results), Rect::new(r - 232.0, foot, 122.0, 32.0));
    }
    view.set(T::TuneFans(FansAction::Start), Rect::new(r - 98.0, foot, 98.0, 32.0));
}

pub(in crate::app::configurations) fn draw(app: &FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = &app.pal;
    let manager = app.configurations.as_ref().unwrap();
    let fans = &manager.fans;
    let card = l.configurations.body;
    let subtitle = format!("Active configuration · {}", manager.current);
    ui::heading(p, pal, l.left, l.head.y + 28.0, "Tune fans", &subtitle, l.right);
    ui::card(p, pal, card);
    match (&fans.active, &fans.results) {
        (Some(active), _) => draw_run(app, active, p, card),
        (None, Some(results)) => {
            draw_heads(app, results, p, card);
            let view = l.configurations.scroll_view;
            let offset = fans.scroll.min(l.configurations.scroll_max);
            let clip = p.clip(view);
            draw_results(app, results, p, (view.x, view.y - offset, card.w - 40.0), true);
            p.restore(clip);
            if let Some((track, thumb)) = scroll::scrollbar(view, view.h + l.configurations.scroll_max, view.h, offset) {
                let active = app.pointer.is_some_and(|(x, y)| track.contains(x, y));
                scroll::draw_scrollbar(p, pal, track, thumb, active);
            }
        }
        (None, None) => draw_setup(app, p, l, focused),
    }

    let saved = |i: usize| {
        let name = fans.results.as_ref().and_then(|results| results.saved[i].as_ref());
        name.map_or_else(|| "Save".to_owned(), |name| format!("Saved: {name}"))
    };
    for (target, label, kind) in [
        (T::TuneFans(FansAction::Save(0)), saved(0), Kind::Secondary),
        (T::TuneFans(FansAction::Save(1)), saved(1), Kind::Secondary),
        (T::TuneFans(FansAction::Save(2)), saved(2), Kind::Secondary),
        (T::TuneFans(FansAction::Less), "−".into(), Kind::Secondary),
        (T::TuneFans(FansAction::More), "+".into(), Kind::Secondary),
        (T::TuneFans(FansAction::Measure), "Measure fans".into(), Kind::Secondary),
        (T::TuneFans(FansAction::Results), "Show results".into(), Kind::Secondary),
        (T::TuneFans(FansAction::Start), "Start".into(), Kind::Primary),
        (T::TuneFans(FansAction::Stop), "Stop".into(), Kind::Secondary),
        (T::ConfigCancel, "Back".into(), Kind::Subtle),
    ] {
        let rect = l.configurations.rect_of(target);
        if rect.w > 0.0 {
            button::draw(p, pal, rect, &label, kind, app.button_look(target, l, focused));
        }
    }
}

fn draw_setup(app: &FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = &app.pal;
    let fans = fans(app);
    let options = app.settings.prefs.tuning;
    let card = l.configurations.body;
    let (x, y, w) = (card.x + 20.0, card.y, card.w - 40.0);
    let r = x + w;
    p.paragraph(Face::Ui, 13.0, x, y + 16.0, w,
        "mdfan runs each load and slows one group of fans at a time to see what it does to the temperatures. Then it offers Silent, Balanced and Cool configurations to save. Start it and leave the PC alone until it is done.",
        pal.muted);

    ui::caption(p, x, y + LOADS_TOP - 10.0, "LOADS", pal.muted);
    for (row, i) in (1..LOADS.len()).enumerate() {
        let target = T::TuneFans(FansAction::Load(i));
        let missing = app.load_unavailable(i);
        let state = if options.load(i) && missing.is_none() { Check::Checked } else { Check::Unchecked };
        checkbox::draw(p, pal, l.configurations.rect_of(target), LOADS[i], state, app.checkbox_look(target, l, focused));
        let cy = y + LOADS_TOP + LOAD_ROW * (row as f32 + 0.5);
        let what = missing.unwrap_or(match i {
            1 => "Compiles the same code over and over",
            2 if fans.tools.blender.is_none() => "Built-in renderer, all CPU cores",
            2 => "Blender, all CPU cores",
            3 => "Blender on the GPU",
            _ => "Blender on the GPU and the CPU",
        });
        p.text(Face::Ui, 12.5, x + TEXT_X, cy, what, pal.muted, w - TEXT_X - STATUS_W - 8.0);
        if fans.maps.get(LOADS[i]).is_some() {
            p.text_right(Face::Ui, 12.5, r, cy, "Measured", ui::ok_ink(pal));
        }
    }
    ui::divider(p, pal, x, y + LOADS_TOP + 4.0 * LOAD_ROW + 5.0, w);

    let less = l.configurations.rect_of(T::TuneFans(FansAction::Less));
    let more = l.configurations.rect_of(T::TuneFans(FansAction::More));
    p.text(Face::Ui, 13.0, x, y + LIMIT_CY, "Temperature limit", pal.text, less.x - x - 8.0);
    let value = Rect::new(less.right(), less.y, more.x - less.right(), less.h);
    p.text_center(Face::Semibold, 13.0, value, &format!("{} °C", options.step_limit_c), pal.text);
    p.paragraph(Face::Ui, 12.0, x, y + LIMIT_CY + 18.0, w,
        "A group of fans is not slowed further once the CPU or the GPU gets this hot. At 100 °C the engine takes the fans back by itself.",
        pal.muted);
    ui::divider(p, pal, x, y + NOTE_TOP - 9.0, w);

    let unmeasured = app.unmeasured();
    if unmeasured > 0 {
        let text = if unmeasured == 1 {
            "1 fan is not measured yet. Measure it first, so it can be slowed as far as it still turns.".to_owned()
        } else {
            format!("{unmeasured} fans are not measured yet. Measure them first, so they can be slowed as far as they still turn.")
        };
        p.paragraph(Face::Ui, 12.5, x, y + NOTE_TOP - 1.0, w - 138.0, &text, pal.text);
    } else {
        p.text(Face::Ui, 12.5, x, y + NOTE_TOP + 15.0, "All fans are measured.", pal.muted, w);
    }

    // The time, what keeps Start disabled, and the latest news, above the buttons.
    let area = Rect::new(x, y + NOTE_TOP + 40.0, w, card.bottom() - FOOT - 6.0 - (y + NOTE_TOP + 40.0));
    let clip = p.clip(area);
    let mut top = area.y;
    let loads = app.chosen_loads().count() as u64;
    if let Ok(plan) = app.load_plan("")
        && loads > 0
    {
        let text = format!("This takes {}. You can use other pages or minimize the window meanwhile.", about(loads * load_seconds(&plan)));
        top += p.paragraph(Face::Semibold, 12.5, x, top, w, &text, pal.text) + 3.0;
    }
    if let Some((note, trouble)) = &fans.note {
        top += p.paragraph(Face::Ui, 12.5, x, top, w, note, if *trouble { pal.danger } else { pal.text }) + 3.0;
    }
    if let Err(why) = app.tune_fans_ready() {
        p.paragraph(Face::Ui, 12.5, x, top, w, &why, pal.danger);
    }
    p.restore(clip);
}

fn draw_run(app: &FanApp, active: &Active, p: &mut Painter, card: Rect) {
    let pal = &app.pal;
    let (x, y, w) = (card.x + 20.0, card.y, card.w - 40.0);
    let r = x + w;
    let item = &active.items[active.at];
    let place = format!("Load {} of {} · {} left", active.at + 1, active.items.len(), about(active.seconds_left()));
    let place_w = p.text_right(Face::Ui, 12.5, r, y + 27.0, &place, pal.muted);
    p.text(Face::Semibold, 16.0, x, y + 26.0, LOADS[item.load], pal.text, w - place_w - 12.0);
    ui::duty_bar(p, pal, Rect::new(x, y + 44.0, w, 5.0), Some(active.overall() * 100.0));
    let stage = active.current.as_ref().filter(|current| current.working)
        .map_or_else(|| "Starting the load".to_owned(), |current| current.run.stage());
    p.text(Face::Ui, 13.0, x, y + 68.0, &stage, pal.text, w);
    ui::divider(p, pal, x, y + 88.0, w);

    let block = app.status.as_ref().filter(|_| app.view.reading());
    let degrees = |value: Option<f32>| value.filter(|value| value.is_finite()).map_or("—".to_owned(), |value| format!("{value:.1} °C"));
    for (i, (caption, value)) in [
        ("CPU", degrees(block.map(|block| block.cpu_package))),
        ("GPU", degrees(block.map(|block| block.gpu_core))),
        ("LIMIT", format!("{} °C", app.settings.prefs.tuning.step_limit_c)),
    ].into_iter().enumerate() {
        let (left, width) = column(x, w, i);
        ui::caption(p, left, y + 106.0, caption, pal.muted);
        p.text(Face::Semibold, 20.0, left, y + 130.0, &value, pal.text, width);
    }
    ui::divider(p, pal, x, y + 152.0, w);

    ui::caption(p, x, y + 170.0, "LOADS", pal.muted);
    for (row, item) in active.items.iter().enumerate() {
        let cy = y + 194.0 + 28.0 * row as f32;
        p.text(Face::Ui, 13.0, x, cy, LOADS[item.load], pal.text, TEXT_X - 8.0);
        let (text, ink): (String, Rgb) = match &item.state {
            State::Waiting => ("Waiting".into(), pal.muted),
            State::Running => (format!("Running · {:.0}%", active.progress() * 100.0), pal.text),
            State::Done => ("Measured".into(), ui::ok_ink(pal)),
            State::Failed(why) => (format!("Not measured: {why}"), pal.danger),
        };
        p.text(Face::Ui, 13.0, x + TEXT_X, cy, &text, ink, w - TEXT_X);
    }
    ui::divider(p, pal, x, y + 312.0, w);
    let next = active.waiting().next().map_or("the results", |item| LOADS[item.load]);
    p.text(Face::Semibold, 13.0, x, y + 331.0, &format!("Next: {next}"), pal.text, w);
    let clip = p.clip(Rect::new(x, y + 344.0, w, (card.bottom() - FOOT - 6.0 - (y + 344.0)).max(0.0)));
    let used = p.paragraph(Face::Ui, 12.5, x, y + 346.0, w,
        "The fans run at fixed speeds until this is over, then their curves take over again. You can use other pages or minimize the window, but keep other work off the PC.",
        pal.muted);
    if let Some((note, _)) = &fans(app).note {
        p.paragraph(Face::Ui, 12.5, x, y + 349.0 + used, w, note, pal.danger);
    }
    p.restore(clip);
}

/// The presets' names, above their Save buttons.
fn draw_heads(app: &FanApp, results: &Results, p: &mut Painter, card: Rect) {
    let pal = &app.pal;
    let (x, y, w) = (card.x + 20.0, card.y, card.w - 40.0);
    for (i, preset) in results.presets.iter().flatten().enumerate().take(results.saved.len()) {
        let (left, width) = column(x, w, i);
        p.text(Face::Semibold, 17.0, left, y + 26.0, preset.style.name(), pal.text, width);
    }
    // The latest good news goes beside Back, where it stays in sight.
    if let Some((note, false)) = &fans(app).note {
        let left = x + 88.0;
        let area = Rect::new(left, card.bottom() - FOOT - 1.0, w - 88.0, 36.0);
        let clip = p.clip(area);
        let height = p.paragraph_height(Face::Ui, 12.5, area.w, note);
        p.paragraph(Face::Ui, 12.5, left, area.y + ((area.h - height) / 2.0).max(0.0), area.w, note, pal.text);
        p.restore(clip);
    }
}

/// Draws wrapped text, or only measures it. Its height.
fn text(p: &mut Painter, paint: bool, at: (f32, f32, f32), face: Face, words: &str, ink: Rgb) -> f32 {
    let (x, y, w) = at;
    if paint { p.paragraph(face, 12.0, x, y, w, words, ink) } else { p.paragraph_height(face, 12.0, w, words) }
}

/// The scrolled part of the results from `at` (left, top, width) down: what each preset is
/// expected to do, what each group of fans does under each load, and why the presets are as
/// they are. Its height; `paint` is false to measure it only.
fn draw_results(app: &FanApp, results: &Results, p: &mut Painter, at: (f32, f32, f32), paint: bool) -> f32 {
    let pal = &app.pal;
    let fans = fans(app);
    let (x, start, w) = at;
    let mut y = start;
    if let Some((note, true)) = &fans.note {
        y += text(p, paint, (x, y, w), Face::Ui, note, pal.danger) + 10.0;
    }
    let caption = |p: &mut Painter, y: &mut f32, words: &str| {
        if paint {
            ui::caption(p, x, *y + 8.0, words, pal.muted);
        }
        *y += 22.0;
    };
    match &results.presets {
        Err(why) => y += text(p, paint, (x, y, w), Face::Ui, why, pal.danger) + 14.0,
        Ok(presets) => {
            caption(p, &mut y, "EXPECTED UNDER LOAD");
            let mut tallest = 0.0_f32;
            for (i, preset) in presets.iter().enumerate().take(results.saved.len()) {
                let (left, width) = column(x, w, i);
                let mut line = y;
                for expected in &preset.expected {
                    line += text(p, paint, (left, line, width), Face::Semibold, &expected.load, pal.text);
                    let gpu = expected.gpu.map_or_else(String::new, |gpu| format!(" · GPU {gpu:.0} °C"));
                    let words = format!("CPU {:.0} °C{gpu}", expected.cpu);
                    line += text(p, paint, (left, line, width), Face::Ui, &words, pal.text);
                    line += text(p, paint, (left, line, width), Face::Ui, &format!("Fans at {:.0}%", expected.duty), pal.muted) + 8.0;
                }
                tallest = tallest.max(line - y);
            }
            y += tallest + 10.0;
        }
    }

    caption(p, &mut y, "WHAT THE FANS DO");
    let words = "In brackets: how much cooler it is with the fans at full speed than at the lowest speed tested.";
    y += text(p, paint, (x, y, w), Face::Ui, words, pal.muted) + 8.0;
    for map in fans.maps.loads() {
        let title = format!("{} · measured {}", map.load, age(map.unix_s));
        y += text(p, paint, (x, y, w), Face::Semibold, &title, pal.text);
        for (what, groups) in effects(map) {
            y += text(p, paint, (x, y, w), Face::Ui, &format!("{what}: {}", groups.join(", ")), pal.text);
        }
        y += 10.0;
    }

    if let Ok(presets) = &results.presets {
        caption(p, &mut y, "WHY");
        let mut tallest = 0.0_f32;
        for (i, preset) in presets.iter().enumerate().take(results.saved.len()) {
            let (left, width) = column(x, w, i);
            let mut line = y;
            for note in &preset.notes {
                line += text(p, paint, (left, line, width), Face::Ui, note, pal.text) + 8.0;
            }
            tallest = tallest.max(line - y);
        }
        y += tallest;
    }
    y - start
}

/// Which groups help the CPU, the GPU or neither under this load, leaving out what is empty.
fn effects(map: &LoadMap) -> impl Iterator<Item = (&'static str, Vec<String>)> {
    let (mut cpu, mut gpu, mut neither, mut untested) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for group in &map.groups {
        let Some(effect) = group.effect() else {
            untested.push(group.name.clone());
            continue;
        };
        let by = |rise: f32| (rise > TOLERANCE_C).then(|| format!("{} ({rise:.0} °C)", group.name));
        let (cools_cpu, cools_gpu) = (by(effect.cpu_rise), effect.gpu_rise.and_then(by));
        if cools_cpu.is_none() && cools_gpu.is_none() {
            neither.push(group.name.clone());
        }
        cpu.extend(cools_cpu);
        gpu.extend(cools_gpu);
    }
    [("Helps the CPU", cpu), ("Helps the GPU", gpu), ("Helps neither", neither), ("Too hot to slow down", untested)]
        .into_iter()
        .filter(|(_, groups)| !groups.is_empty())
}

/// How long ago a load was measured.
fn age(unix_s: u64) -> String {
    match (logic::unix_now_ms() / 1000).saturating_sub(unix_s) / 86_400 {
        0 => "in the last 24 hours".into(),
        1 => "1 day ago".into(),
        days => format!("{days} days ago"),
    }
}
