//! Renders every screen of the window to PNGs, headless: `cargo test -p fanctl -- --ignored
//! shots`. The same `draw_all` a live frame uses, on a bare `Bitmap` + `Painter`, light and
//! dark, at the default (1100 × 720) and the minimum (860 × 600) window size. No window, no
//! clock, nothing elevated.

#[cfg(test)]
mod render {
    use crate::app::{FanApp, Layout, T};
    use crate::demo::DemoStatus;
    use crate::engine::Command;
    use crate::logic::{self, BuiltIn, H, MIN_H, MIN_W, Page, W};
    use crate::shm::StatusSource;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as DEMO_BOARD;
    use fanctl_core::config::{Config, FunctionKind};
    use fanctl_core::configurations::{Configurations, Name};
    use fanctl_core::fancontrol_import;
    use fanctl_core::status::EngineState;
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
            Config::example(),
            false,
            None,
            Box::new(DemoStatus::new(Config::example())),
            None,
        ).with_configurations(None, Name::default())
    }

    fn render(app: &mut FanApp, page: Page, name: &str, dark: bool, dir: &std::path::Path, size: (f32, f32)) {
        if app.page != page {
            app.go_to_page(page);
        }
        if page == Page::Settings { app.show_signin_for_test(); }
        app.set_theme_for_test(dark);
        let (w, h) = size;
        let mut bmp = Bitmap::new((w * 1.5) as u32, (h * 1.5) as u32);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.5);
        if page == Page::Sensors && name.starts_with("sensors-mix") {
            let layout = Layout::compute(&mut p, app, w, h);
            app.hover_history_for_test(&layout, 0.77);
        }
        app.draw_all(&mut p, (w, h), false, true, |_, _| {});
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

    fn setup_shots(tag: &str, dark: bool, dir: &std::path::Path, size: (f32, f32)) {
        let mut config = Config::generic();
        config.profiles.retain(|profile| profile.name != "Case");
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None)
            .with_configurations(None, Name::default());
        let now = std::time::Instant::now();
        let press = |app: &mut FanApp, target| app.setup_press_for_test(target, now);
        app.setup_poll_for_test(now);
        press(&mut app, T::FindFans);
        render(&mut app, Page::Fans, &format!("find-fans-header{tag}"), dark, dir, size);
        for index in 0..8 {
            press(&mut app, T::SetupPrimary);
            app.setup_poll_for_test(now);
            if index == 0 {
                render(&mut app, Page::Fans, &format!("find-fans-identify{tag}"), dark, dir, size);
            }
            for _ in 0..5 {
                app.setup_poll_for_test(now);
            }
            if index == 0 {
                render(&mut app, Page::Fans, &format!("find-fans-answer{tag}"), dark, dir, size);
            }
            if [0, 1, 5].contains(&index) {
                press(&mut app, T::SetupPrimary);
                if index == 5 {
                    app.setup_select_for_test(3);
                    render(&mut app, Page::Fans, &format!("find-fans-assign{tag}"), dark, dir, size);
                }
                press(&mut app, T::SetupPrimary);
            } else {
                press(&mut app, T::SetupNo);
            }
        }
        render(&mut app, Page::Fans, &format!("find-fans-summary{tag}"), dark, dir, size);
        assert!(app.pending.is_empty());
        press(&mut app, T::SetupPrimary);
        assert!(!app.pending.is_empty());
        assert_eq!(app.edit.channels[5].profile.as_deref(), Some("Case"));
    }

    struct ShotStore(std::path::PathBuf);

    impl Drop for ShotStore {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn configuration_shots(store: &Configurations, tag: &str, dark: bool, dir: &std::path::Path, size: (f32, f32)) {
        let mut app = fresh_app().with_configurations(Some(store.clone()), Name::default());
        app.open_configurations_for_test();
        render(&mut app, Page::Overview, &format!("configurations{tag}"), dark, dir, size);
        let mut tuning = fresh_app().with_configurations(Some(store.clone()), Name::default());
        tuning.open_configurations_for_test();
        tuning.tuning_shot(false);
        render(&mut tuning, Page::Overview, &format!("ai-tuning{tag}"), dark, dir, size);
        tuning.tuning_options_shot();
        render(&mut tuning, Page::Overview, &format!("ai-options{tag}"), dark, dir, size);
        tuning.configuration_action_for_test(T::ConfigCancel, 0);
        tuning.tuning_shot(true);
        render(&mut tuning, Page::Overview, &format!("ai-preview{tag}"), dark, dir, size);
        let mut repeat = fresh_app().with_configurations(Some(store.clone()), Name::default());
        repeat.open_configurations_for_test();
        repeat.tuning_repeat_shot();
        render(&mut repeat, Page::Overview, &format!("ai-repeat{tag}"), dark, dir, size);
        type Shot = (&'static str, fn(&mut FanApp));
        let shots: [Shot; 4] = [
            ("ai-running", |app| app.tuning_running_shot(false)),
            ("ai-leave", |app| app.tuning_running_shot(true)),
            ("ai-missing", |app| app.tuning_missing_shot()),
            ("ai-preview-fans", |app| app.tuning_fans_shot()),
        ];
        for (name, stage) in shots {
            let mut app = fresh_app().with_configurations(Some(store.clone()), Name::default());
            app.open_configurations_for_test();
            stage(&mut app);
            render(&mut app, Page::Overview, &format!("{name}{tag}"), dark, dir, size);
        }
        app.configuration_action_for_test(T::ConfigNew, 0);
        render(&mut app, Page::Overview, &format!("configuration-new{tag}"), dark, dir, size);
        app.configuration_action_for_test(T::ConfigCancel, 0);
        app.edit.channels[0].name = "CPU cooler".into();
        app.refresh_edits_for_test(logic::unix_now_ms());
        app.configuration_action_for_test(T::ConfigSwitch, 1);
        render(&mut app, Page::Overview, &format!("configuration-switch-pending{tag}"), dark, dir, size);
    }

    fn render_sensors(dark: bool, tag: &str, dir: &std::path::Path, size: (f32, f32)) {
        let config = Config::example();
        let demo = DemoStatus::new(config.clone()).with_history();
        let mut app = FanApp::new(config, false, None, Box::new(demo), None)
            .with_configurations(None, Name::default());
        let now = logic::unix_now_ms();
        for age in (0..60).rev() {
            app.poll_for_test(now - age * 1000);
        }
        render(&mut app, Page::Sensors, &format!("sensors{tag}"), dark, dir, size);
        app.select_sensor(2); // Case Temp (Mix)
        app.show_history_rpm_for_test();
        render(&mut app, Page::Sensors, &format!("sensors-mix{tag}"), dark, dir, size);
    }

    fn import_review() -> FanApp {
        let json = br#"{"FanControl":{
            "FanCurves":[
                {"Name":"CPU curve","SelectedTempSource":{"Identifier":"/intelcpu/0/temperature/22","NickName":"CPU Package"},
                 "Points":["27,24","62,51","87,100"],
                 "HysteresisConfig":{"HysteresisValueUp":2,"HysteresisValueDown":3,
                  "ResponseTimeUp":3,"ResponseTimeDown":4,"IgnoreHysteresisAtLimits":true}},
                {"Name":"Rear follows CPU","SelectedControl":{"Identifier":"/lpc/nct6687d/control/0"}},
                {"Name":"Case mix","SelectedFanCurves":[{"Name":"CPU curve"},{"Name":"Rear follows CPU"}]}
            ],
            "Controls":[
                {"NickName":"CPU fan","Enable":true,"Identifier":"/lpc/nct6687d/control/0",
                 "SelectedFanCurve":{"Name":"CPU curve"},"MinimumPercent":26,"SelectedStart":41},
                {"NickName":"Rear","Enable":true,"Identifier":"/lpc/nct6687d/control/2",
                 "SelectedFanCurve":{"Name":"Rear follows CPU"},"MinimumPercent":33},
                {"NickName":"Front","Enable":false,"Identifier":"/lpc/nct6687d/control/3"}
            ]
        }}"#;
        let import = fancontrol_import::from_json(json, Some(DEMO_BOARD)).unwrap();
        let config = import.config.clone();
        let mut app = FanApp::new(config.clone(), false, None, Box::new(DemoStatus::new(config)), None)
            .with_configurations(None, Name::default());
        app.go_to_page(Page::Settings);
        app.show_import(Ok(import));
        app
    }

    /// An engine that publishes but controls nothing (`state`: `Failed` or `Starting`), with the
    /// message the daemon writes for that case. No header is manual except `unconfirmed`, whose
    /// mode the engine never reports as BIOS control.
    fn not_controlling(state: EngineState, message: &str, unconfirmed: Option<usize>, now: u64) -> FanApp {
        let mut app = fresh_app();
        let mut demo = DemoStatus::new(Config::example());
        prime(&mut app, &mut demo, 62, now - 1000);
        let mut block = demo.poll().unwrap();
        block.unix_ms = now;
        block.state = state as u32;
        block.set_message(message);
        for (index, channel) in block.channels.iter_mut().enumerate() {
            channel.manual = if unconfirmed == Some(index) { 2 } else { 0 };
            channel.target_duty = f32::NAN;
            channel.applied_duty = f32::NAN;
        }
        app.step_for_test(Some(block), now);
        app
    }

    #[test]
    #[ignore = "writes every screen's PNGs for visual review"]
    fn shots() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("screenshots");
        std::fs::create_dir_all(&dir).unwrap();
        let scratch = ShotStore(dir.with_file_name(format!(".config-shots-{}", std::process::id())));
        std::fs::create_dir(&scratch.0).unwrap();
        let store = Configurations::new(scratch.0.clone());
        store.initialize(&Config::example()).unwrap();
        store.create(&Name::parse("Night").unwrap(), &Config::generic()).unwrap();
        let sizes = [("", (W, H)), ("-min", (MIN_W, MIN_H))];

        for (dark, theme) in [(false, ""), (true, "-dark")] {
            for (size_tag, size) in sizes {
                let tag = format!("{size_tag}{theme}");

                // 1. Overview (running, with a full minute of history for the drift caption).
                let now = logic::unix_now_ms();
                let mut a = fresh_app();
                let mut demo = DemoStatus::new(Config::example());
                prime(&mut a, &mut demo, 65, now);
                render(&mut a, Page::Overview, &format!("overview{tag}"), dark, &dir, size);

                // 1b. Overview (a saved configuration the engine has not acknowledged yet).
                let now = logic::unix_now_ms();
                let mut unacknowledged = fresh_app().with_configurations(Some(store.clone()), Name::default());
                let mut demo_u = DemoStatus::new(Config::example());
                prime(&mut unacknowledged, &mut demo_u, 65, now);
                render(&mut unacknowledged, Page::Overview, &format!("overview-saved-pending{tag}"), dark, &dir, size);

                // 2. Overview (stopped / engine not running).
                let now = logic::unix_now_ms();
                let mut stopped = fresh_app();
                stopped.step_for_test(None, now);
                render(&mut stopped, Page::Overview, &format!("overview-stopped{tag}"), dark, &dir, size);

                // 3. Overview (paused).
                let now = logic::unix_now_ms();
                let mut paused = fresh_app();
                let mut demo_p = DemoStatus::new(Config::example());
                prime(&mut paused, &mut demo_p, 62, now - 2000);
                demo_p.command(Command::Pause).unwrap();
                prime(&mut paused, &mut demo_p, 2, now);
                render(&mut paused, Page::Overview, &format!("overview-paused{tag}"), dark, &dir, size);

                // 4. Overview (sensor missing: GPU core stopped 42 s ago).
                let now = logic::unix_now_ms();
                let mut missing = fresh_app();
                let mut demo_m = DemoStatus::losing(Config::example(), Some(BuiltIn::Gpu), 21);
                prime(&mut missing, &mut demo_m, 62, now);
                render(
                    &mut missing,
                    Page::Overview,
                    &format!("overview-sensor-missing{tag}"),
                    dark,
                    &dir,
                    size,
                );

                // 4b. Overview (header recovery needed: an earlier process left SYS_FAN5 manual
                // and its hand-back could not be confirmed at startup). The text is the daemon's.
                let now = logic::unix_now_ms();
                let mut recovery = not_controlling(
                    EngineState::Failed,
                    "Recovery needed: exit mdfan from the tray, then run `fanctl-poc release all` as administrator. \
                     No manual writes until then; retrying. Unconfirmed on BIOS control: SYS_FAN5 \
                     (SYS_FAN5: header is still manual).",
                    Some(6),
                    now,
                );
                render(&mut recovery, Page::Overview, &format!("overview-recovery{tag}"), dark, &dir, size);

                // 4c. Overview (the selected configuration could not be loaded at startup).
                let now = logic::unix_now_ms();
                let mut unavailable = not_controlling(
                    EngineState::Failed,
                    "Configuration unavailable. mdfan controls no fan; every header reads BIOS control. \
                     Default.toml: profile \"Case\": temperatures must strictly increase",
                    None,
                    now,
                );
                render(&mut unavailable, Page::Overview, &format!("overview-config-unavailable{tag}"), dark, &dir, size);

                // 4d. Overview (headers recorded by an earlier process cannot be checked yet
                // because Fan Control is running: still starting, nothing written).
                let now = logic::unix_now_ms();
                let mut waiting = not_controlling(
                    EngineState::Starting,
                    "Checking headers recorded by an earlier process: Fan Control is running. No manual writes until then.",
                    None,
                    now,
                );
                render(&mut waiting, Page::Overview, &format!("overview-starting-recorded{tag}"), dark, &dir, size);

                // 5. Curves (Case profile with 2 unsaved changes).
                let now = logic::unix_now_ms();
                let mut curves = fresh_app();
                let mut demo_c = DemoStatus::new(Config::example());
                prime(&mut curves, &mut demo_c, 65, now);
                curves.show_profile(2);
                make_case_edits(&mut curves, now);
                render(&mut curves, Page::Curves, &format!("curves{tag}"), dark, &dir, size);
                if tag == "-min-dark" {
                    for (kind, name) in [(2, "linear"), (3, "trigger"), (4, "auto"), (5, "sync"), (6, "mix")] {
                        let mut typed = fresh_app();
                        typed.go_to_page(Page::Curves);
                        typed.add_for_test(T::AddCurve, kind);
                        render(&mut typed, Page::Curves, &format!("curves-{name}{tag}"), dark, &dir, size);
                    }
                }
                render(&mut import_review(), Page::Settings, &format!("import-summary{tag}"), dark, &dir, size);

                // 6. Sensors (history with duty and RPM, each with a different editor).
                render_sensors(dark, &tag, &dir, size);

                // 7. Fans (with an active Identify countdown on Rear).
                let now = logic::unix_now_ms();
                let mut fans = fresh_app();
                let mut demo_f = DemoStatus::new(Config::example());
                prime(&mut fans, &mut demo_f, 12, now - 2000);
                demo_f.command(Command::Identify(2)).unwrap();
                prime(&mut fans, &mut demo_f, 2, now); // countdown at 4 s
                render(&mut fans, Page::Fans, &format!("fans{tag}"), dark, &dir, size);

                let mut stalled = demo_f.poll().unwrap();
                stalled.unix_ms = now;
                stalled.channels[1].rpm = 0;
                stalled.channels[1].stalled = 1;
                stalled.channels[4].rpm = 0;
                stalled.channels[4].stalled = 1;
                fans.step_for_test(Some(stalled), now);
                render(&mut fans, Page::Overview, &format!("overview-stalled{tag}"), dark, &dir, size);
                render(&mut fans, Page::Fans, &format!("fans-stalled{tag}"), dark, &dir, size);
                let mut thresholds = fresh_app();
                for (index, start, duration, stop) in [(2, 38, 1500, 18), (3, 45, 0, 20)] {
                    let ch = &mut thresholds.edit.channels[index];
                    ch.min_duty = 0;
                    ch.start_duty = start;
                    ch.start_duration_ms = duration;
                    ch.stop_duty = stop;
                }
                thresholds.start_stop_for_test();
                thresholds.refresh_edits_for_test(now);
                render(&mut thresholds, Page::Fans, &format!("fans-start-stop{tag}"), dark, &dir, size);

                // 7b. Measure: two fans measured, one part-way through its run, one waiting.
                let mut measure = fresh_app();
                let mut demo_m = DemoStatus::new(Config::example());
                prime(&mut measure, &mut demo_m, 12, now);
                let measured = |index: u8, header: &str, max_rpm: u16, min: (u8, u16), start: Option<u8>| fanctl_core::calibration::Fan {
                    index, header: header.into(), max_rpm, min_duty: min.0, min_rpm: min.1, stops: start.is_some(), start_duty: start,
                    start_ms: if start.is_some() { 2_000 } else { 0 }, table: vec![(100, max_rpm), (min.0, min.1)], unix_s: 0,
                };
                measure.measure_view_for_test(
                    vec![measured(0, "CPU_FAN", 1790, (25, 520), Some(35)), measured(1, "PUMP_FAN", 2840, (50, 1610), None)],
                    2,
                    vec![4],
                );
                render(&mut measure, Page::Fans, &format!("fans-measure{tag}"), dark, &dir, size);
                setup_shots(&tag, dark, &dir, size);
                configuration_shots(&store, &tag, dark, &dir, size);
                render(&mut fans, Page::Settings, &format!("settings{tag}"), dark, &dir, size);

                // 8. Settings as the next window start shows a failed standalone update once.
                let mut failed = fresh_app();
                failed.show_update_record_for_test("version=9.9.9\r\nexit=1\r\n");
                render(&mut failed, Page::Settings, &format!("settings-update-failed{tag}"), dark, &dir, size);

                // 9. Settings after a check found a newer PawnIO release.
                let mut pawnio = fresh_app();
                pawnio.show_pawnio_for_test(Some("2.2.0.0"), "2.3.0");
                render(&mut pawnio, Page::Settings, &format!("settings-pawnio{tag}"), dark, &dir, size);
            }
        }
    }
}
