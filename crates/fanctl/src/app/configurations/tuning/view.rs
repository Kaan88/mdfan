use super::super::{ConfigLayout, Layout, ui};
use super::options::{FIELDS, OFF, duration};
use super::{FanApp, GOALS, LOADS, T, TuneAction::*, proposal};
use mdshared_ui::controls::button::{self, Kind};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::toggle::{self, Toggle};

fn row(index: usize) -> f32 {
    98. + 44. * index as f32
}

fn option_row(index: usize) -> f32 {
    72. + 44. * index as f32
}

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
                Rect::new(x + w * i as f32 / 3., y + 305., w / 3. - 14., 32.),
            );
        }
        return;
    }
    if session.options {
        let (left, right) = option_columns(x, w);
        for i in 0..LOADS.len() {
            let cy = y + option_row(i);
            if i > 0 {
                let (tw, th) = (toggle::TOGGLE_W, toggle::TOGGLE_H);
                let toggle = Rect::new(left.1 - tw, cy - th / 2., tw, th);
                view.set(T::Tune(Load(i)), toggle);
            }
            view.set(
                T::Tune(Less(i)),
                Rect::new(right.1 - 150., cy - 15., 30., 30.),
            );
            view.set(
                T::Tune(More(i)),
                Rect::new(right.1 - 30., cy - 15., 30., 30.),
            );
        }
        view.set(T::Tune(Defaults), Rect::new(r - 134., y + 418., 134., 32.));
        return;
    }
    if session.recording.is_none() {
        view.set(T::Tune(Options), Rect::new(r - 82., y + 14., 82., 30.));
        if !session.previous && app.tune_match().is_some() {
            view.set(T::Tune(Match), Rect::new(r - 252., y + 14., 162., 30.));
        }
    }
    for i in 0..LOADS.len() {
        let top = y + row(i) - 15.;
        view.set(T::Tune(Noise(i)), Rect::new(r - 88., top, 82., 30.));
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
    if let Some(proposals) = &s.preview {
        p.paragraph(Face::Ui, 13., x, y+18., w,
            "Each column starts from the same configuration. Save a copy, then switch to it and repeat the same loads to measure the result.", pal.muted);
        for (i, proposal) in proposals.iter().enumerate() {
            let left = x + w * i as f32 / 3.;
            let col = w / 3. - 14.;
            p.text(Face::Semibold, 17., left, y + 76., GOALS[i], pal.text, col);
            ui::divider(p, pal, left, y + 94., col);
            if let Some(proposal) = proposal {
                for (j, &[id, point, old, duty]) in proposal.edits.iter().enumerate() {
                    let profile = &proposal.config.profiles[id];
                    let t = profile.speed_profile[point].0;
                    let cy = y + 117. + j as f32 * 46.;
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
                        cy + 18.,
                        &format!("{t} °C   {old}% → {duty}%"),
                        pal.text,
                        col,
                    );
                }
            } else {
                p.text(
                    Face::Ui,
                    13.,
                    left,
                    y + 120.,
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
    } else {
        let options = app.settings.prefs.tuning;
        let results = before.map_or(&s.round.results, |b| &b.results);
        let differs = app
            .tune_match()
            .filter(|_| s.recording.is_none() && !s.previous);
        let intro = if let Some((_, what)) = differs {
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
        p.paragraph(
            Face::Ui,
            13.,
            x,
            y + 14.,
            w - if differs.is_some() { 268. } else { 98. },
            &intro,
            pal.muted,
        );
        for (dx, label) in [
            (0., "WORKLOAD"),
            (112., "CPU P95"),
            (181., "GPU P95"),
            (250., "DUTY"),
            (316., "TIME"),
            (w - 173., "WORK"),
            (w - 80., "NOISE"),
        ] {
            ui::caption(p, x + dx, y + 62., label, pal.muted);
        }
        for (i, result) in results.iter().enumerate() {
            let cy = y + row(i);
            ui::divider(p, pal, x, cy - 22., w);
            p.text(Face::Semibold, 13., x, cy, LOADS[i], pal.text, 109.);
            let active = s.recording.as_ref().filter(|run| run.load == i);
            if let Some(run) = active {
                let elapsed = run.elapsed();
                let progress =
                    if run.cooling && elapsed >= u64::from(run.options.cooldown_seconds.max(1)) {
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
                    x + 112.,
                    cy,
                    &progress,
                    pal.text,
                    w - 300.,
                );
            } else if let Some(v) = result {
                let gpu = v
                    .gpu
                    .as_ref()
                    .map_or("—".into(), |g| format!("{:.1}°", g.p95));
                for (dx, text) in [
                    (112., format!("{:.1}°", v.cpu.p95)),
                    (181., gpu),
                    (250., format!("{:.1}%", v.mean_duty())),
                    (316., format!("{}:{:02}", v.seconds / 60, v.seconds % 60)),
                ] {
                    p.text(Face::Ui, 13., x + dx, cy, &text, pal.text, 64.);
                }
                if let Some(n) = v.completed_units {
                    p.text(Face::Ui, 13., r - 173., cy, &n.to_string(), pal.text, 75.);
                }
                button(p, T::Tune(Noise(i)), v.noise, Kind::Secondary);
            } else {
                let hint = if s.previous {
                    "Not recorded"
                } else if s.recording.is_none() && !options.load(i) {
                    OFF
                } else if let Some(skip) =
                    s.round.skipped[i].filter(|&skip| skip != OFF || s.recording.is_some())
                {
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
                p.text(Face::Ui, 12.5, x + 112., cy, hint, pal.muted, w - 215.);
            }
        }
        ui::divider(p, pal, x, y + 296., w);
        let note = app
            .description()
            .filter(|_| s.recording.is_none() && !s.previous)
            .and_then(|board| proposal::note(&app.saved, board));
        let hint = if let Some(run) = &s.recording {
            format!(
                "Each phase warms up for {} and measures for {}. Work counts completed builds or frames. Leaving AI tuning cancels the suite. You can minimize this window.",
                duration(run.options.warmup_seconds),
                duration(run.options.measure_seconds)
            )
        } else if let Some(note) = &note {
            format!("{note} Copy sends nothing online.")
        } else {
            "Duty is the mean across assigned headers. Measurements stay in this window. Copy sends nothing online: paste the prompt into your AI for Silent, Balanced and Cool proposals.".into()
        };
        p.paragraph(
            Face::Ui,
            12.5,
            x,
            y + 310.,
            w,
            &hint,
            if note.is_some() { pal.text } else { pal.muted },
        );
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
        y + 365.,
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
    ui::caption(p, left.0, y + 32., "WORKLOADS", pal.muted);
    ui::caption(p, right.0, y + 32., "TIMING AND LIMITS", pal.muted);
    for i in 0..LOADS.len() {
        let cy = y + option_row(i);
        let col = left.1 - left.0;
        ui::divider(p, pal, left.0, cy - 22., col);
        ui::divider(p, pal, right.0, cy - 22., col);
        p.text(Face::Ui, 13., left.0, cy, LOADS[i], pal.text, col - 70.);
        if i == 0 {
            let tw = p.measure(Face::Ui, 12.5, "Always on");
            p.text(
                Face::Ui,
                12.5,
                left.1 - tw,
                cy,
                "Always on",
                pal.muted,
                tw + 1.,
            );
        } else {
            let target = T::Tune(Load(i));
            let look = app.button_look(target, l, focused);
            toggle::draw_toggle(
                p,
                pal,
                l.configurations.rect_of(target),
                &Toggle::new(options.load(i)),
                toggle::Look {
                    hovered: look.hovered,
                    pressed: look.pressed,
                    focused: look.focused,
                    disabled: look.disabled,
                },
            );
        }
        p.text(Face::Ui, 13., right.0, cy, FIELDS[i], pal.text, col - 156.);
        let value = Rect::new(right.1 - 120., cy - 15., 90., 30.);
        p.text_center(Face::Semibold, 13., value, &options.text(i), pal.text);
        for (target, label) in [(T::Tune(Less(i)), "−"), (T::Tune(More(i)), "+")] {
            button::draw(
                p,
                pal,
                l.configurations.rect_of(target),
                label,
                Kind::Secondary,
                app.button_look(target, l, focused),
            );
        }
    }
    let note = format!(
        "The suite takes up to {} min with these options. Stop limits are optional: your CPU and GPU already throttle themselves when hot. Use the same options when you repeat a run, so the results compare.",
        options.suite_minutes()
    );
    p.paragraph(Face::Ui, 12.5, x, y + 292., w, &note, pal.muted);
    let target = T::Tune(Defaults);
    button::draw(
        p,
        pal,
        l.configurations.rect_of(target),
        "Reset to defaults",
        Kind::Secondary,
        app.button_look(target, l, focused),
    );
}
