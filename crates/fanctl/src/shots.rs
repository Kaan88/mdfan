//! Renders every screen of the window to PNGs, headless: `cargo test -p fanctl -- --ignored
//! shots`. The same `draw_all` a live frame uses, on a bare `Bitmap` + `Painter`, light and
//! dark, at the default (1100 × 720) and the minimum (860 × 600) window size. No window, no
//! clock, nothing elevated.

#[cfg(test)]
mod render {
    use crate::app::{FanApp, Layout};
    use crate::demo::DemoStatus;
    use crate::engine::Command;
    use crate::logic::{self, BuiltIn, H, MIN_H, MIN_W, Page, W};
    use crate::shm::StatusSource;
    use fanctl_core::config::{Config, FunctionKind};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};

    /// Feeds `ticks` seconds of demo readings into `app`, ending at `now_ms`.
    fn prime(app: &mut FanApp, demo: &mut DemoStatus, ticks: u64, now_ms: u64) {
        let start = now_ms.saturating_sub(ticks * 1000);
        for k in 0..ticks {
            let mut block = demo.poll().unwrap();
            let at = start + (k + 1) * 1000;
            block.unix_ms = at;
            app.step_for_test(Some(block), at);
        }
    }

    fn fresh_app() -> FanApp {
        FanApp::new(
            Config::balanced(),
            false,
            None,
            Box::new(DemoStatus::new(Config::balanced())),
            None,
        )
    }

    fn render(app: &mut FanApp, page: Page, name: &str, dark: bool, dir: &std::path::Path, size: (f32, f32)) {
        app.go_to_page(page);
        app.set_theme_for_test(dark);
        let (w, h) = size;
        let mut bmp = Bitmap::new((w * 1.5) as u32, (h * 1.5) as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.5);
        if page == Page::Sensors && name.starts_with("sensors-mix") {
            let layout = Layout::compute(&mut p, app, w, h);
            app.hover_history_for_test(&layout, 0.77);
        }
        app.draw_all(&mut p, w, h, false, true);
        let path = dir.join(format!("{name}.png"));
        bmp.write_png(&path).unwrap();
        println!("{}", path.display());
    }

    /// Two edits pending on the Case profile, matching the Curves and Sensors mockups.
    fn make_case_edits(app: &mut FanApp, now: u64) {
        app.edit.profiles[2].speed_profile[4].1 = 60;
        if let FunctionKind::Standard { deviance, .. } = &mut app.edit.profiles[2].function.kind {
            *deviance = Some(2.5);
        }
        app.refresh_edits_for_test(now);
    }

    fn render_sensors(dark: bool, tag: &str, dir: &std::path::Path, size: (f32, f32)) {
        let mut config = Config::balanced();
        for (profile, name) in config.profiles.iter_mut().zip(["CPU", "Pump", "Case"]) {
            for channel in &mut config.channels {
                if channel.profile.as_ref() == Some(&profile.name) {
                    channel.profile = Some(name.into());
                }
            }
            profile.name = name.into();
        }
        for channel in &mut config.channels {
            channel.name = logic::header(usize::from(channel.index)).into();
        }
        let demo = DemoStatus::new(config.clone()).with_history();
        let mut app = FanApp::new(config, false, None, Box::new(demo), None);
        let now = logic::unix_now_ms();
        for age in (0..60).rev() {
            app.poll_for_test(now - age * 1000);
        }
        render(&mut app, Page::Sensors, &format!("sensors{tag}"), dark, dir, size);
        app.select_sensor(3); // Case Temp (Mix)
        app.show_history_rpm_for_test();
        render(&mut app, Page::Sensors, &format!("sensors-mix{tag}"), dark, dir, size);
    }

    #[test]
    #[ignore = "writes the Sensors page PNGs for visual review"]
    fn shots_sensors() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        for (dark, theme) in [(false, ""), (true, "-dark")] {
            for (size_tag, size) in [("", (W, H)), ("-min", (MIN_W, MIN_H))] {
                render_sensors(dark, &format!("{size_tag}{theme}"), &dir, size);
            }
        }
    }

    #[test]
    #[ignore = "writes every screen's PNGs for visual review"]
    fn shots() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        let sizes = [("", (W, H)), ("-min", (MIN_W, MIN_H))];

        for (dark, theme) in [(false, ""), (true, "-dark")] {
            for (size_tag, size) in sizes {
                let tag = format!("{size_tag}{theme}");

                // 1. Overview (running, with a full minute of history for the drift caption).
                let now = logic::unix_now_ms();
                let mut a = fresh_app();
                let mut demo = DemoStatus::new(Config::balanced());
                prime(&mut a, &mut demo, 65, now);
                render(&mut a, Page::Overview, &format!("overview{tag}"), dark, &dir, size);

                // 2. Overview (stopped / engine not running).
                let now = logic::unix_now_ms();
                let mut stopped = fresh_app();
                stopped.step_for_test(None, now);
                render(&mut stopped, Page::Overview, &format!("overview-stopped{tag}"), dark, &dir, size);

                // 3. Overview (paused).
                let now = logic::unix_now_ms();
                let mut paused = fresh_app();
                let mut demo_p = DemoStatus::new(Config::balanced());
                prime(&mut paused, &mut demo_p, 62, now - 2000);
                demo_p.command(Command::Pause).unwrap();
                prime(&mut paused, &mut demo_p, 2, now);
                render(&mut paused, Page::Overview, &format!("overview-paused{tag}"), dark, &dir, size);

                // 4. Overview (sensor missing: GPU core stopped 42 s ago).
                let now = logic::unix_now_ms();
                let mut missing = fresh_app();
                let mut demo_m = DemoStatus::losing(Config::balanced(), Some(BuiltIn::Gpu), 21);
                prime(&mut missing, &mut demo_m, 62, now);
                render(
                    &mut missing,
                    Page::Overview,
                    &format!("overview-sensor-missing{tag}"),
                    dark,
                    &dir,
                    size,
                );

                // 5. Curves (Case profile with 2 unsaved changes).
                let now = logic::unix_now_ms();
                let mut curves = fresh_app();
                let mut demo_c = DemoStatus::new(Config::balanced());
                prime(&mut curves, &mut demo_c, 65, now);
                curves.show_profile(2);
                make_case_edits(&mut curves, now);
                render(&mut curves, Page::Curves, &format!("curves{tag}"), dark, &dir, size);

                // 6. Sensors (history with duty and RPM, each with a different editor).
                render_sensors(dark, &tag, &dir, size);

                // 7. Fans (with an active Identify countdown on Back).
                let now = logic::unix_now_ms();
                let mut fans = fresh_app();
                let mut demo_f = DemoStatus::new(Config::balanced());
                prime(&mut fans, &mut demo_f, 12, now - 2000);
                demo_f.command(Command::Identify(2)).unwrap();
                prime(&mut fans, &mut demo_f, 2, now); // countdown at 4 s
                render(&mut fans, Page::Fans, &format!("fans{tag}"), dark, &dir, size);
            }
        }
    }
}
