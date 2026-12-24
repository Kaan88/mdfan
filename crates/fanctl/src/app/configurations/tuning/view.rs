use super::super::{ConfigLayout, Layout, ui};
use super::measure::NOISE;
use super::options::{FIELDS, FIRST_LIMIT, OFF, PRESETS, duration};
use super::{FanApp, GOALS, LOADS, T, TuneAction::*, proposal};
use fanctl_core::board::BoardDescription;
use fanctl_core::config::Config;
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::toggle::{self, Toggle};

fn row(index: usize) -> f32 {
    96. + 40. * index as f32
}

fn option_row(index: usize) -> f32 {
    116. + 40. * index as f32
}

/// The left edge and width of the Quiet, Audible and Loud buttons, from the right edge.
const NOISE_COLUMNS: [(f32, f32); 3] = [(-184., 57.), (-123., 67.), (-52., 52.)];
/// Where the text under the results or options starts, and where the last message starts at
/// the earliest.
const TEXT_TOP: f32 = 284.;
const MESSAGE_TOP: f32 = 362.;

/// The left and right edge of the workload column and of the timing column.
fn option_columns(x: f32, w: f32) -> ((f32, f32), (f32, f32)) {
    let col = w / 2. - 20.;
    ((x, x + col), (x + w - col, x + w))
}

pub(in crate::app::configurations) fn layout(view: &mut ConfigLayout, app: &FanApp) {
    let session = &app.configurations.as_ref().unwrap().tuning;
    view.body.h = 470.;
    let x = view.body.x + 20.;
    let y = view.body.y;
    let w = view.body.w - 40.;
    let r = x + w;
    view.set(T::ConfigCancel, Rect::new(x, y + 418., 76., 32.));
    if session.preview.is_some() {
        for i in 0..3 {
            view.set(
                T::Tune(Save(i)),
                Rect::new(x + w * i as f32 / 3., y + 312., w / 3. - 14., 32.),
            );
        }
        return;
    }
    if session.options {
        let (left, right) = option_columns(x, w);
        let third = (right.1 - right.0 - 12.) / 3.;
        for i in 0..PRESETS.len() {
            let left = right.0 + (third + 6.) * i as f32;
            view.set(T::Tune(Preset(i)), Rect::new(left, y + 36., third, 30.));
        }
        let (tw, th) = (toggle::TOGGLE_W, toggle::TOGGLE_H);
        for i in 0..LOADS.len() {
            let cy = y + option_row(i);
            if i > 0 {
                let toggle = Rect::new(left.1 - tw, cy - th / 2., tw, th);
                view.set(T::Tune(Load(i)), toggle);
            }
            let (mut end, mut width) = (right.1, 150.);
            if i >= FIRST_LIMIT {
                let limit = i - FIRST_LIMIT;
                let toggle = Rect::new(right.1 - tw, cy - th / 2., tw, th);
                view.set(T::Tune(Limit(limit)), toggle);
                if !app.settings.prefs.tuning.limited(limit) {
                    continue;
                }
                (end, width) = (toggle.x - 10., 116.);
            }
            view.set(T::Tune(Less(i)), Rect::new(end - width, cy - 15., 30., 30.));
            view.set(T::Tune(More(i)), Rect::new(end - 30., cy - 15., 30., 30.));
        }
        view.set(T::Tune(Defaults), Rect::new(r - 134., y + 418., 134., 32.));
        return;
    }
    if session.recording.is_none() {
        view.set(T::Tune(Options), Rect::new(r - 82., y + 14., 82., 30.));
        if !session.previous && app.tune_match().is_some() {
            view.set(T::Tune(Match), Rect::new(r - 252., y + 14., 162., 30.));
        }
        for i in
            (0..LOADS.len()).filter(|&i| !session.previous && session.round.results[i].is_some())
        {
            for (k, (dx, width)) in NOISE_COLUMNS.into_iter().enumerate() {
                let rect = Rect::new(r + dx, y + row(i) - 14., width, 28.);
                view.set(T::Tune(Noise(i, k + 1)), rect);
            }
        }
    }
    if session.recording.is_some() {
        view.set(T::Tune(Cancel), Rect::new(r - 112., y + 418., 112., 32.));
    } else {
        if session.round.parent.is_some() {
            view.set(T::Tune(Compare), Rect::new(x + 86., y + 418., 120., 32.));
        }
        view.set(T::Tune(Run), Rect::new(r - 361., y + 418., 112., 32.));
        view.set(T::Tune(Copy), Rect::new(r - 241., y + 418., 122., 32.));
        view.set(T::Tune(Paste), Rect::new(r - 112., y + 418., 112., 32.));
    }
}

/// The fans that follow curve `id`, by the user's names. For this window only: the prompt uses
/// the board's header names.
pub(super) fn fans<'a>(cfg: &'a Config, board: &BoardDescription, id: usize) -> Vec<&'a str> {
    let curve = &cfg.profiles[id].name;
    cfg.channels
        .iter()
        .filter(|c| cfg.profile_for(c) == Some(curve))
        .filter_map(|c| {
            let header = board.headers.get(usize::from(c.index))?.name;
            Some(
                Some(c.name.trim())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(header),
            )
        })
        .collect()
}

/// As many whole names as fit in `width`, and how many are left out. One name always stays:
/// when even that is too long, the caller shortens it in front of the count.
pub(super) fn fan_line(p: &mut Painter, names: &[&str], width: f32) -> (String, String) {
    let label = if names.len() == 1 { "Fan" } else { "Fans" };
    let line = |shown: usize| {
        let more = names.len().saturating_sub(shown);
        (
            format!("{label}: {}", names[..shown].join(", ")),
            if more == 0 {
                String::new()
            } else {
                format!(" +{more} more")
            },
        )
    };
    for shown in (2..=names.len()).rev() {
        let (text, more) = line(shown);
        if p.measure(Face::Ui, 12., &text) + p.measure(Face::Ui, 12., &more) <= width {
            return (text, more);
        }
    }
    line(names.len().min(1))
}

/// Which enabled loads the detected tools cannot run, before a run.
fn missing(app: &FanApp) -> Option<String> {
    let s = &app.configurations.as_ref()?.tuning;
    if s.recording.is_some() || s.previous {
        return None;
    }
    s.tools
        .as_ref()?
        .missing(gpu_present(app), &app.settings.prefs.tuning)
}

/// Without a reading engine nothing is known about the GPU, so nothing is claimed.
fn gpu_present(app: &FanApp) -> bool {
    app.status
        .as_ref()
        .filter(|_| app.view.reading())
        .is_none_or(|s| s.gpu_core.is_finite())
}

pub(in crate::app::configurations) fn draw(
    app: &FanApp,
    p: &mut Painter,
    l: &Layout,
    focused: bool,
) {
    let m = app.configurations.as_ref().unwrap();
    let s = &m.tuning;
    let pal = &app.pal;
    let card = l.configurations.body;
    let (x, y, w) = (card.x + 20., card.y, card.w - 40.);
    let r = x + w;
    let parent = s.round.parent.as_ref();
    let before = parent.filter(|_| s.previous);
    let title = if s.preview.is_some() {
        "Compare proposals"
    } else if s.options {
        "AI tuning options"
    } else {
        "AI tuning"
    };
    let subtitle = if let Some(previous) = before {
        format!("Previous measurements · {}", previous.name)
    } else {
        format!("Active configuration · {}", m.current)
    };
    ui::heading(p, pal, l.left, l.head.y + 28., title, &subtitle, l.right);
    ui::card(p, pal, card);
    let button = |p: &mut Painter, target, text: &str, kind| {
        let rect = l.configurations.rect_of(target);
        if rect.w > 0. {
            button::draw(
                p,
                pal,
                rect,
                text,
                kind,
                app.button_look(target, l, focused),
            );
        }
    };
    // The paragraphs under the table or options, one below the other.
    let mut texts: Vec<(String, _)> = Vec::new();
    if let Some(text) = missing(app).filter(|_| s.preview.is_none()) {
        texts.push((text, pal.text));
    }
    if let Some(proposals) = &s.preview {
        p.paragraph(Face::Ui, 13., x, y+18., w,
            "Each column starts from the same configuration. Save a copy, then switch to it and repeat the same loads to measure the result.", pal.muted);
        for (i, proposal) in proposals.iter().enumerate() {
            let left = x + w * i as f32 / 3.;
            let col = w / 3. - 14.;
            p.text(Face::Semibold, 17., left, y + 72., GOALS[i], pal.text, col);
            ui::divider(p, pal, left, y + 89., col);
            if let Some(proposal) = proposal {
                for (j, &[id, point, old, duty]) in proposal.edits.iter().enumerate() {
                    let profile = &proposal.config.profiles[id];
                    let t = profile.speed_profile[point].0;
                    let cy = y + 106. + j as f32 * 51.;
                    p.text(
                        Face::Ui,
                        12.,
                        left,
                        cy,
                        &format!("#{id} · {}", profile.name),
                        pal.muted,
                        col,
                    );
                    p.text(
                        Face::Semibold,
                        13.,
                        left,
                        cy + 16.,
                        &format!("{t} °C   {old}% → {duty}%"),
                        pal.text,
                        col,
                    );
                    let names = app
                        .description()
                        .map_or_else(Vec::new, |board| fans(&app.saved, board, id));
                    let (text, more) = fan_line(p, &names, col);
                    let room = col - p.measure(Face::Ui, 12., &more);
                    let end = left + p.text(Face::Ui, 12., left, cy + 32., &text, pal.text, room);
                    p.text(Face::Ui, 12., end, cy + 32., &more, pal.text, col);
                }
            } else {
                p.text(
                    Face::Ui,
                    13.,
                    left,
                    y + 114.,
                    "Keep current settings",
                    pal.muted,
                    col,
                );
            }
            let label = s.saved[i]
                .as_ref()
                .map_or("Save copy", |name| name.as_str());
            button(p, T::Tune(Save(i)), label, Kind::Secondary);
        }
    } else if s.options {
        draw_options(app, p, l, focused);
        texts.push(("Stop limits are optional: your CPU and GPU already throttle themselves when hot. Use the same options when you repeat a run, so the results compare.".into(), pal.muted));
    } else {
        let options = app.settings.prefs.tuning;
        let results = before.map_or(&s.round.results, |b| &b.results);
        let differs = app
            .tune_match()
            .filter(|_| s.recording.is_none() && !s.previous);
        let intro = if let Some(run) = &s.recording {
            run.progress().text()
        } else if let Some((_, what)) = differs {
            format!("{what} differ from the previous run.")
        } else if s.previous {
            "Previous readings for comparison. Choose Current to resume testing.".into()
        } else if let Some(b) = parent {
            format!(
                "Repeat the same loads as {}. Use Previous to compare results.",
                b.name
            )
        } else {
            format!(
                "Runs up to {} min of workloads in sequence. Leave the PC idle meanwhile.",
                options.suite_minutes()
            )
        };
        if s.recording.is_some() {
            p.text(Face::Semibold, 15., x, y + 28., &intro, pal.text, w);
        } else {
            let room = w - if differs.is_some() { 268. } else { 98. };
            p.paragraph(Face::Ui, 13., x, y + 14., room, &intro, pal.muted);
        }
        for (dx, label) in [
            (0., "WORKLOAD"),
            (92., "CPU P95"),
            (156., "GPU P95"),
            (220., "DUTY"),
            (280., "TIME"),
            (w - 242., "WORK"),
            (w - 184., "NOISE"),
        ] {
            ui::caption(p, x + dx, y + 62., label, pal.muted);
        }
        let tasks = s
            .tools
            .as_ref()
            .map(|tools| tools.plan(gpu_present(app), &options));
        for (i, result) in results.iter().enumerate() {
            let cy = y + row(i);
            ui::divider(p, pal, x, cy - 20., w);
            p.text(Face::Semibold, 13., x, cy, LOADS[i], pal.text, 88.);
            let active = s.recording.as_ref().filter(|run| run.load == i);
            if let Some(run) = active {
                let elapsed = run.elapsed();
                let progress = if run.progress().waiting {
                    "Waiting to cool below your limit".into()
                } else if run.cooling {
                    format!(
                        "Cooling down · {} s",
                        u64::from(run.options.cooldown_seconds).saturating_sub(elapsed)
                    )
                } else {
                    let stage = if elapsed < u64::from(run.options.warmup_seconds) {
                        "Warming up"
                    } else {
                        "Measuring"
                    };
                    let left = run.options.phase_seconds().saturating_sub(elapsed);
                    format!("{stage} · {}:{:02} left", left / 60, left % 60)
                };
                p.text(
                    Face::Semibold,
                    13.,
                    x + 92.,
                    cy,
                    &progress,
                    pal.text,
                    w - 92.,
                );
            } else if let Some(v) = result {
                let gpu = v
                    .gpu
                    .as_ref()
                    .map_or("—".into(), |g| format!("{:.1}°", g.p95));
                for (dx, text) in [
                    (92., format!("{:.1}°", v.cpu.p95)),
                    (156., gpu),
                    (220., format!("{:.1}%", v.mean_duty())),
                    (280., format!("{}:{:02}", v.seconds / 60, v.seconds % 60)),
                ] {
                    p.text(Face::Ui, 13., x + dx, cy, &text, pal.text, 58.);
                }
                if let Some(n) = v.completed_units {
                    p.text(Face::Ui, 13., r - 242., cy, &n.to_string(), pal.text, 54.);
                }
                if s.recording.is_some() || s.previous {
                    p.text(Face::Ui, 13., r - 184., cy, v.noise, pal.muted, 184.);
                }
                for (k, label) in NOISE.into_iter().enumerate().skip(1) {
                    let kind = if v.noise == label {
                        Kind::Primary
                    } else {
                        Kind::Secondary
                    };
                    button(p, T::Tune(Noise(i, k)), label, kind);
                }
            } else {
                let idle = s.recording.is_none();
                let hint = if s.previous {
                    "Not recorded"
                } else if idle && !options.load(i) {
                    OFF
                } else if idle && tasks.as_ref().is_some_and(|t| t[i].is_none()) {
                    "Will be skipped"
                } else if let Some(skip) = s.round.skipped[i].filter(|&skip| skip != OFF || !idle) {
                    skip
                } else {
                    [
                        "No generated load",
                        "rustc · optimized library",
                        "Blender or built-in renderer",
                        "Blender · CUDA",
                        "Blender · CUDA + CPU",
                    ][i]
                };
                p.text(Face::Ui, 12.5, x + 92., cy, hint, pal.muted, w - 92.);
            }
        }
        ui::divider(p, pal, x, y + row(LOADS.len()) - 20., w);
        let note = app
            .description()
            .filter(|_| s.recording.is_none() && !s.previous)
            .and_then(|board| proposal::note(&app.saved, board));
        texts.push(if let Some(run) = &s.recording {
            (format!(
                "Each phase warms up for {} and measures for {}. Work counts builds, CPU frames or GPU sample blocks. You can minimize this window. mdfan asks before leaving AI tuning stops the suite.",
                duration(run.options.warmup_seconds),
                duration(run.options.measure_seconds)
            ), pal.muted)
        } else if let Some(note) = note {
            (format!("{note} Copy sends nothing online."), pal.text)
        } else {
            ("Duty is the mean across assigned headers. Choose a noise rating again to clear it. Copy sends nothing online: paste the prompt into your AI for Silent, Balanced and Cool proposals.".into(), pal.muted)
        });
        button(p, T::Tune(Options), "Options", Kind::Secondary);
        button(p, T::Tune(Match), "Use previous options", Kind::Secondary);
        button(
            p,
            T::Tune(Compare),
            if s.previous { "Current" } else { "Previous" },
            Kind::Secondary,
        );
        button(p, T::Tune(Cancel), "Cancel suite", Kind::Secondary);
        let ready = s.round.ready();
        button(
            p,
            T::Tune(Run),
            if ready { "Run again" } else { "Run suite" },
            if ready {
                Kind::Secondary
            } else {
                Kind::Primary
            },
        );
        button(
            p,
            T::Tune(Copy),
            "Copy AI prompt",
            if ready {
                Kind::Primary
            } else {
                Kind::Secondary
            },
        );
        button(p, T::Tune(Paste), "Preview reply", Kind::Secondary);
    }
    let mut top = y + if s.options {
        option_row(LOADS.len()) - 12.
    } else {
        TEXT_TOP
    };
    for (text, ink) in &texts {
        p.paragraph(Face::Ui, 12.5, x, top, w, text, *ink);
        top += p.paragraph_height(Face::Ui, 12.5, w, text) + 3.;
    }
    // Options stay editable while the engine is stopped, so its state is no error there.
    let error = s.error.or_else(|| {
        app.tune_ready()
            .err()
            .filter(|_| !s.options && s.recording.is_none())
    });
    p.paragraph(
        Face::Ui,
        13.,
        x,
        top.max(y + MESSAGE_TOP),
        r - x,
        error.unwrap_or(&s.notice),
        if error.is_some() {
            pal.danger
        } else {
            pal.text
        },
    );
    button(p, T::ConfigCancel, "Back", Kind::Subtle);
}

fn draw_options(app: &FanApp, p: &mut Painter, l: &Layout, focused: bool) {
    let pal = &app.pal;
    let options = app.settings.prefs.tuning;
    let card = l.configurations.body;
    let (x, y, w) = (card.x + 20., card.y, card.w - 40.);
    let (left, right) = option_columns(x, w);
    let col = left.1 - left.0;
    let button = |p: &mut Painter, target, label: &str, kind| {
        let rect = l.configurations.rect_of(target);
        if rect.w > 0. {
            button::draw(
                p,
                pal,
                rect,
                label,
                kind,
                app.button_look(target, l, focused),
            );
        }
    };
    let switch = |p: &mut Painter, target, on| {
        let look = app.button_look(target, l, focused);
        toggle::draw_toggle(
            p,
            pal,
            l.configurations.rect_of(target),
            &Toggle::new(on),
            toggle::Look {
                hovered: look.hovered,
                pressed: look.pressed,
                focused: look.focused,
                disabled: look.disabled,
            },
        );
    };
    ui::caption(p, left.0, y + 22., "SUITE LENGTH", pal.muted);
    let length = format!("Up to {} min", options.suite_minutes());
    p.text(Face::Semibold, 17., left.0, y + 50., &length, pal.text, col);
    ui::caption(p, right.0, y + 22., "TIME PRESET", pal.muted);
    for (i, (label, _)) in PRESETS.into_iter().enumerate() {
        let kind = if options.preset() == Some(i) {
            Kind::Primary
        } else {
            Kind::Secondary
        };
        button(p, T::Tune(Preset(i)), label, kind);
    }
    ui::caption(p, left.0, y + 84., "WORKLOADS", pal.muted);
    ui::caption(p, right.0, y + 84., "TIMES AND LIMITS", pal.muted);
    for i in 0..LOADS.len() {
        let cy = y + option_row(i);
        ui::divider(p, pal, left.0, cy - 20., col);
        ui::divider(p, pal, right.0, cy - 20., col);
        p.text(Face::Ui, 13., left.0, cy, LOADS[i], pal.text, col - 70.);
        if i == 0 {
            p.text_right(Face::Ui, 12.5, left.1, cy, "Always on", pal.muted);
        } else {
            switch(p, T::Tune(Load(i)), options.load(i));
        }
        if i >= FIRST_LIMIT {
            let on = options.limited(i - FIRST_LIMIT);
            switch(p, T::Tune(Limit(i - FIRST_LIMIT)), on);
            if !on {
                p.text(
                    Face::Ui,
                    13.,
                    right.0,
                    cy - 8.,
                    FIELDS[i],
                    pal.text,
                    col - 50.,
                );
                let off = "Off (hardware protection only)";
                p.text(Face::Ui, 12., right.0, cy + 9., off, pal.muted, col - 50.);
                continue;
            }
        }
        let less = l.configurations.rect_of(T::Tune(Less(i)));
        let more = l.configurations.rect_of(T::Tune(More(i)));
        p.text(
            Face::Ui,
            13.,
            right.0,
            cy,
            FIELDS[i],
            pal.text,
            less.x - right.0 - 4.,
        );
        let value = Rect::new(less.right(), less.y, more.x - less.right(), 30.);
        p.text_center(Face::Semibold, 13., value, &options.text(i), pal.text);
        button(p, T::Tune(Less(i)), "−", Kind::Secondary);
        button(p, T::Tune(More(i)), "+", Kind::Secondary);
    }
    button(p, T::Tune(Defaults), "Reset to defaults", Kind::Secondary);
}
