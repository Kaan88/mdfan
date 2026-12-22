use super::measure::Runner;
use super::options::Options;
use super::workload::Task;
use super::*;
use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
use fanctl_core::config::Config;
use fanctl_core::configurations::Configurations;
use fanctl_core::status::{EngineState, StatusBlock};

struct Fake(u64);
impl Runner for Fake {
    fn start(_: Task, _: std::time::Duration) -> Option<Self> {
        Some(Self(0))
    }
    fn progress(&mut self) -> Option<u64> {
        self.0 += 1;
        Some(self.0)
    }
}

fn block(cfg: &Config) -> StatusBlock {
    let mut s = StatusBlock {
        state: EngineState::Running as u32,
        pid: 12,
        cpu_package: 45.,
        gpu_core: 39.,
        config_revision: named_revision(cfg.revision(), "Default"),
        ..Default::default()
    };
    s.set_board(BOARD.name, BOARD.headers.len());
    for c in &mut s.channels {
        c.controlled = 1;
        c.manual = 1;
        c.applied_duty = 35.;
        c.rpm_valid = 1;
        c.rpm = 750;
    }
    for (i, sensor) in cfg.sensors.iter().enumerate() {
        fanctl_core::status::write_padded(&mut s.sensors[i].name, &sensor.name);
        s.sensors[i].value = 45.;
        s.sensor_count += 1;
    }
    s
}

fn simulate(cfg: &Config) -> Round {
    let mut s = block(cfg);
    let plan = [
        Some(Task::Idle),
        Some(Task::Rust("fake".into())),
        Some(Task::Render("fake".into(), "CPU")),
        Some(Task::Render("fake".into(), "GPU")),
        Some(Task::Render("fake".into(), "MIXED")),
    ];
    let mut run = Recording::<Fake>::new(&s, cfg, plan, Options::default());
    let mut round = Round::default();
    for second in 1..=1320 {
        s.tick = second;
        s.unix_ms = second * 1000;
        s.cpu_package = if second < 60 {
            90.
        } else {
            [42., 64., 81., 50., 76.][run.load]
        };
        s.gpu_core = [39., 43., 48., 71., 74.][run.load];
        for c in &mut s.channels {
            c.applied_duty = [32., 45., 61., 49., 65.][run.load];
        }
        let done = run.push(&s, cfg, BOARD, &mut round.results).unwrap();
        assert_eq!(done, second == 1320);
    }
    round.complete = true;
    round
}

fn reply(id: &str) -> String {
    format!(
        r#"{{"trial":"{id}","silent":[[0,2,36]],"balanced":[[0,2,38],[2,1,32]],"cool":[[0,2,45],[2,2,45]]}}"#
    )
}

impl FanApp {
    pub(crate) fn tuning_options_shot(&mut self) {
        self.tune_action(TuneAction::Options);
        assert!(self.configurations.as_ref().unwrap().tuning.options);
    }

    /// A finished repeat whose options no longer match its source, on fans that may stop.
    pub(crate) fn tuning_repeat_shot(&mut self) {
        self.tuning_shot(false);
        for c in &mut self.saved.channels {
            c.stop_duty = 45;
        }
        self.settings.prefs.tuning.measure_seconds = 60;
        let session = &mut self.configurations.as_mut().unwrap().tuning;
        session.round.parent = Some(Parent {
            name: "Default".into(),
            options: Options::default(),
            results: session.round.results.clone(),
            edits: vec![],
        });
    }

    pub(crate) fn tuning_shot(&mut self, preview: bool) {
        let cfg = self.saved.clone();
        let mut s = block(&cfg);
        s.unix_ms = crate::logic::unix_now_ms();
        self.step_for_test(Some(s), s.unix_ms);
        self.tune_action(TuneAction::Open);
        let session = &mut self.configurations.as_mut().unwrap().tuning;
        session.round.results = simulate(&cfg).results;
        session.round.complete = true;
        if preview {
            let (trial, _) = proposal::prompt(&session.round, &cfg, BOARD);
            session.trial = Some(trial.clone());
            session.review(&reply(&trial), &cfg, BOARD).unwrap();
        }
    }
}

#[test]
fn one_click_sequence_excludes_warmup_counts_work_and_omits_no_tach() {
    let cfg = Config::example();
    let round = simulate(&cfg);
    assert!(round.ready());
    let idle = round.results[0].as_ref().unwrap();
    assert_eq!(idle.cpu.p95, 42.);
    assert_eq!(idle.seconds, 180);
    assert_eq!(idle.completed_units, None);
    for report in round.results[1..].iter().flatten() {
        assert_eq!(report.completed_units, Some(180));
    }
    let data = serde_json::to_value(idle).unwrap();
    assert_eq!(data["headers"]["SYS_FAN2"]["rpm"], serde_json::Value::Null);
    assert_eq!(data["headers"]["SYS_FAN1"]["rpm"]["mean"], 750.);
    assert_eq!(data["cpu"]["samples"], 181);
}

#[test]
fn aborted_or_incomplete_work_is_not_a_baseline() {
    let cfg = Config::example();
    let mut s = block(&cfg);
    let mut run = Recording::<Fake>::new(
        &s,
        &cfg,
        [Some(Task::Idle), None, Some(Task::Native), None, None],
        Options::default(),
    );
    let mut r = Round::default();
    for n in 1..=270 {
        s.tick = n;
        s.unix_ms = n * 1000;
        assert!(!run.push(&s, &cfg, BOARD, &mut r.results).unwrap());
    }
    assert_eq!(run.load, 2);
    assert!(run.skipped[1].is_some());
    assert!(!r.ready());
    for bad in [
        StatusBlock { pid: 13, ..s },
        StatusBlock {
            unix_ms: 275_000,
            ..s
        },
    ] {
        assert!(run.push(&bad, &cfg, BOARD, &mut r.results).is_err());
    }
    // A missing reading is fatal once it outlasts a brief gap.
    s.cpu_package = f32::NAN;
    for n in 271..=274 {
        s.tick = n;
        s.unix_ms = n * 1000;
        let result = run.push(&s, &cfg, BOARD, &mut r.results);
        assert_eq!(result.is_err(), n == 274);
    }
    assert!(r.results[2].is_none());
}

#[test]
fn prompt_omits_user_names_and_paths_and_binds_reply_to_results() {
    let mut cfg = Config::example();
    cfg.channels[0].name = "Private header".into();
    crate::logic::rename_sensor(&mut cfg, 0, "Private sensor");
    cfg.channels[0].profile = Some("Private curve".into());
    cfg.profiles[0].name = "Private curve".into();
    let mut round = simulate(&cfg);
    round.key = ("Private config".into(), cfg.revision(), BOARD.name);
    let (trial, text) = proposal::prompt(&round, &cfg, BOARD);
    assert!(!text.contains("Private"));
    assert!(!text.contains("fake"));
    for key in [
        "silent",
        "balanced",
        "cool",
        "CPU_FAN",
        "swing_per_min",
        "rustc",
        "Combined",
        "completed_units",
        "\"warmup_seconds\":60",
        "throttle themselves",
    ] {
        assert!(text.contains(key), "{key}");
    }
    round.results[0].as_mut().unwrap().noise = "Loud";
    let (new, _) = proposal::prompt(&round, &cfg, BOARD);
    assert!(proposal::preview(&reply(&trial), &new, &cfg, BOARD).is_err());
}

#[test]
fn reject_out_of_bounds_duplicates_decreases_and_protected_outputs_atomically() {
    let cfg = Config::example();
    let good = reply("A");
    let parse = |text: &str, c: &Config| proposal::preview(text, "A", c, BOARD);
    assert!(parse(&format!("```json\n{good}\n```"), &cfg).is_ok());
    for bad in [
        "[0,2,34]",
        "[0,2,101]",
        "[0,2,38],[0,2,39]",
        "[1,0,69]",
        "[0,3,53]",
        "[99,0,10]",
        "[0,0,31]",
        "[2,2,35]",
        "[0,1,29]",
        "[0,2,36,1]",
    ] {
        assert!(
            parse(&good.replace("[0,2,36]", bad), &cfg).is_err(),
            "{bad}"
        );
    }
    assert!(parse(&good.replace("\"trial\"", "\"extra\":1,\"trial\""), &cfg).is_err());
    assert!(parse(&" ".repeat(4097), &cfg).is_err());
    let mut other = cfg.clone();
    other.channels[1].profile = Some("CPU".into());
    assert!(parse(&good, &other).is_err());
    other = cfg.clone();
    other.nvidia_profile = Some("CPU".into());
    assert!(parse(&good, &other).is_err());
    other = cfg.clone();
    other.channels[2].stop_duty = 35;
    assert!(parse(&good, &other).is_err());
    other = cfg.clone();
    other.profiles.push(fanctl_core::config::Profile {
        name: "Follower".into(),
        curve: fanctl_core::config::Curve::Sync {
            source: "CPU".into(),
            offset: 0,
            proportional: false,
        },
        speed_profile: vec![],
        sensor: String::new(),
        function: Default::default(),
    });
    assert!(parse(&good, &other).is_err());
}

fn fixture() -> (tempfile::TempDir, Configurations, FanApp) {
    let dir = tempfile::tempdir().unwrap();
    let store = Configurations::new(dir.path().to_owned());
    let cfg = Config::example();
    store.initialize(&cfg).unwrap();
    let mut app = FanApp::new(
        cfg.clone(),
        false,
        None,
        Box::new(crate::demo::DemoStatus::new(cfg)),
        None,
    )
    .with_configurations(Some(store.clone()), Name::default());
    app.open_configurations_for_test();
    (dir, store, app)
}

#[test]
fn independent_copies_do_not_switch_and_repeat_requires_matching_loads() {
    let (_dir, store, mut app) = fixture();
    let original = store.contents(&Name::default()).unwrap();
    store
        .create(&Name::parse("AI Silent 1").unwrap(), &Config::generic())
        .unwrap();
    app.tuning_shot(true);
    for i in 0..3 {
        assert!(app.tune_enabled(TuneAction::Save(i)));
        app.tune_action(TuneAction::Save(i));
        assert!(!app.tune_enabled(TuneAction::Save(i)));
    }
    assert_eq!(store.active().unwrap(), Name::default());
    assert_eq!(store.contents(&Name::default()).unwrap(), original);
    assert_eq!(app.saved, Config::example());
    assert!(app.pending.is_empty());
    let silent = Name::parse("AI Silent 2").unwrap();
    let mut expected = Config::example();
    expected.profiles[0].speed_profile[2].1 = 36;
    assert_eq!(store.load(&silent, Some(BOARD)).unwrap(), expected);
    let m = app.configurations.as_mut().unwrap();
    let session = &mut m.tuning;
    session.select((silent.to_string(), expected.revision(), BOARD.name));
    assert!(session.round.parent.is_some());
    assert!(!session.round.ready());
    session.round.results = simulate(&expected).results;
    session.round.complete = true;
    assert!(session.round.ready());
    let (_, prompt) = proposal::prompt(&session.round, &expected, BOARD);
    assert!(prompt.contains("\"edits_applied\":[[0,2,40,36]]"));
    session.round.results[3] = None;
    assert!(!session.round.ready());
}

#[test]
fn running_requires_clean_confirmed_status_and_stops_on_stall_or_switch() {
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    let original = app.status.unwrap();
    assert!(app.tune_ready().is_ok());
    for mutation in 0..5 {
        let mut s = original;
        match mutation {
            0 => s.channels[1].stalled = 1,
            1 => s.channels[2].identify = 1,
            2 => s.config_revision = 0,
            3 => s.channels[0].manual = 0,
            _ => s.channels[0].controlled = 0,
        }
        app.configurations.as_mut().unwrap().tuning.recording = Some(Recording::new(
            &original,
            &app.saved,
            [Some(Task::Idle), None, None, None, None],
            Options::default(),
        ));
        app.status = Some(s);
        assert!(app.tick_tuning());
        assert!(!app.tuning_recording());
    }
}

#[test]
fn suite_skips_failed_workers_and_does_not_claim_an_idle_only_baseline() {
    struct Failed;
    impl Runner for Failed {
        fn start(_: Task, _: std::time::Duration) -> Option<Self> {
            Some(Self)
        }
        fn progress(&mut self) -> Option<u64> {
            None
        }
    }
    let cfg = Config::generic();
    let mut s = block(&cfg);
    s.gpu_core = f32::NAN;
    let mut run = Recording::<Failed>::new(
        &s,
        &cfg,
        [Some(Task::Idle), None, Some(Task::Native), None, None],
        Options::default(),
    );
    let mut round = Round::default();
    for n in 1..=271 {
        s.tick = n;
        s.unix_ms = n * 1000;
        assert_eq!(
            run.push(&s, &cfg, BOARD, &mut round.results).unwrap(),
            n == 271
        );
    }
    round.complete = true;
    assert!(round.results[0].is_some());
    assert!(round.results[2].is_none());
    assert!(run.skipped[2].is_some());
    assert!(!round.ready());
}

#[test]
fn keyboard_and_pointer_share_distinct_visible_targets_at_minimum_size() {
    use crate::logic::{MIN_H, MIN_W, overlaps};
    use mdshared_ui::gfx::{Gfx, Painter};
    let (_dir, _store, mut app) = fixture();
    let mut bmp = mdshared_text::Bitmap::new(MIN_W as u32, MIN_H as u32);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.);
    for stage in 0..6 {
        match stage {
            1 => app.tuning_shot(false),
            2 => app.tuning_shot(true),
            3 => {
                let session = &mut app.configurations.as_mut().unwrap().tuning;
                session.back();
                session.round.parent = Some(Parent {
                    name: "Default".into(),
                    options: Options::default(),
                    results: session.round.results.clone(),
                    edits: vec![],
                });
            }
            4 => app.settings.prefs.tuning.measure_seconds = 60,
            5 => app.tuning_options_shot(),
            _ => {}
        }
        let layout = super::super::Layout::compute(&mut painter, &app, MIN_W, MIN_H);
        let mut seen = vec![];
        assert_eq!(
            layout
                .rect_of(T::Tune(TuneAction::Match))
                .is_some_and(|r| r.w > 0.),
            stage == 4
        );
        for t in layout.configurations.targets().filter(|t| t.is_button()) {
            let r = layout.rect_of(t).unwrap();
            assert!(r.bottom() <= MIN_H && r.right() <= MIN_W);
            assert!(seen.iter().all(|&other| !overlaps(r, other)));
            seen.push(r);
            if app.enabled(t, &layout) {
                assert_eq!(app.plain_target(&layout, r.cx(), r.cy()), Some(t));
                assert!(app.key_may_activate(t, Some(&layout)));
            }
        }
    }
}

// Intentionally exhaustive: a new field has to be classified for the prompt,
// privacy, eligibility and measurement semantics before Windows CI will pass.
#[test]
fn tuning_contract_covers_configuration_and_status_fields() {
    use fanctl_core::config::*;
    use fanctl_core::status::ChannelStatus;
    let cfg = Config::example();
    let Config {
        poll_interval_ms: _,
        nvidia_profile: _,
        sensors: _,
        tray_sensors: _,
        profiles: _,
        channels: _,
        fan_layout: _,
    } = cfg;
    let Channel {
        index: _,
        name: _,
        profile: _,
        min_duty: _,
        start_duty: _,
        start_duration_ms: _,
        stop_duty: _,
        case_fan: _,
        tach: _,
    } = cfg.channels[0];
    let Profile {
        curve: _,
        name: _,
        sensor: _,
        speed_profile: _,
        function: _,
    } = cfg.profiles[0];
    let Function {
        step_size_min: _,
        step_size_max: _,
        step_size_min_decreasing: _,
        step_size_max_decreasing: _,
        threshold_hopping: _,
        bypass_min_at_extremes: _,
        kind: _,
    } = cfg.profiles[0].function;
    match cfg.profiles[0].function.kind {
        FunctionKind::Identity
        | FunctionKind::Standard {
            deviance: _,
            only_downward: _,
            response_delay: _,
            deviance_decreasing: _,
            response_delay_decreasing: _,
            ignore_hysteresis_at_limits: _,
        } => {}
    }
    let status = block(&cfg);
    let ChannelStatus {
        rpm: _,
        pwm_raw: _,
        manual: _,
        controlled: _,
        identify: _,
        stalled: _,
        rpm_valid: _,
        target_duty: _,
        applied_duty: _,
    } = status.channels[0];
    let StatusBlock {
        magic: _,
        version: _,
        seq: _,
        state: _,
        pid: _,
        sensor_count: _,
        tick: _,
        unix_ms: _,
        config_mtime: _,
        cpu_package: _,
        gpu_core: _,
        channel_count: _,
        config_revision: _,
        board_name: _,
        sensors: _,
        channels: _,
        message: _,
    } = status;
}

#[test]
fn every_board_prompt_agrees_with_preview_for_every_integer_duty() {
    use serde_json::{Value, json};
    for board in fanctl_core::board::BOARDS {
        let cfg = Config::generic_for(board);
        let (id, text) = proposal::prompt(&Round::default(), &cfg, board);
        let template = text.lines().find(|l| l.starts_with("{\"trial\"")).unwrap();
        assert!(
            proposal::preview(template, &id, &cfg, board)
                .unwrap()
                .iter()
                .all(Option::is_none)
        );
        let data: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(data["board"], board.name);
        assert_eq!(data["mdfan"], env!("CARGO_PKG_VERSION"));
        let mut accepted = 0;
        let mut hot = 0;
        for profile in data["curves"].as_array().unwrap() {
            let i = profile["id"].as_u64().unwrap() as usize;
            let points = &cfg.profiles[i].speed_profile;
            assert_eq!(profile["points"].as_array().unwrap().len(), points.len());
            for (j, &(temp, old)) in points.iter().enumerate() {
                let range = &profile["points"][j][3];
                let locked = old == 0
                    || old == 100
                    || profile["headers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|h| h["role"] == "Pump");
                assert_eq!(range.is_null(), locked, "{} {i}:{j}", board.name);
                if temp >= 75. && !locked {
                    assert_eq!(range[0], old, "a hot point never goes down");
                    assert_eq!(range[1], (old + 5).min(100));
                    hot += 1;
                }
                for duty in 0u8..=100 {
                    let allowed = range.as_array().is_some_and(|r| {
                        (r[0].as_u64().unwrap()..=r[1].as_u64().unwrap()).contains(&u64::from(duty))
                    }) && old != duty
                        && (j == 0 || points[j - 1].1 <= duty)
                        && points.get(j + 1).is_none_or(|p| p.1 >= duty);
                    let mut reply: Value = serde_json::from_str(template).unwrap();
                    reply["balanced"] = json!([[i, j, duty]]);
                    let result = proposal::preview(&reply.to_string(), &id, &cfg, board);
                    assert_eq!(result.is_ok(), allowed, "{} {i}:{j} {duty}", board.name);
                    if allowed {
                        assert!(duty.abs_diff(old) <= 5);
                        assert!(duty > old || points.get(j + 1).is_some_and(|p| p.0 <= 75.));
                        accepted += 1;
                    }
                }
            }
        }
        assert!(accepted > 0 && hot > 0);
    }
}

#[test]
fn prompt_follows_composed_curves_without_exporting_their_names() {
    use fanctl_core::config::{Curve, Operation, Profile};
    let mut cfg = Config::example();
    for curve in [
        Curve::Sync {
            source: "CPU".into(),
            offset: -5,
            proportional: true,
        },
        Curve::Mix {
            first: "Private3".into(),
            second: "Case".into(),
            extra: vec!["CPU".into()],
            operation: Operation::Sum,
        },
    ] {
        cfg.profiles.push(Profile {
            name: format!("Private{}", cfg.profiles.len()),
            curve,
            speed_profile: vec![],
            sensor: String::new(),
            function: Default::default(),
        });
    }
    cfg.channels[0].profile = Some("Private4".into());
    cfg.validate_for_board(Some(BOARD)).unwrap();
    let (_, prompt) = proposal::prompt(&Round::default(), &cfg, BOARD);
    assert!(!prompt.contains("Private"));
    let data: serde_json::Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let profiles = &data["curves"];
    assert_eq!(profiles[4]["curve_inputs"], serde_json::json!([3, 2, 0]));
    assert_eq!(profiles[3]["curve"]["offset"], -5);
    assert_eq!(profiles[3]["curve_inputs"], serde_json::json!([0]));
    assert!(profiles[0]["points"][2][3].is_null());
}

#[test]
fn missing_board_temperature_behind_an_offset_stops_tuning() {
    use fanctl_core::config::{CustomSensor, SensorKind};
    let board = &fanctl_core::board::BOARDS[1];
    let mut cfg = Config::generic_for(board);
    cfg.sensors.push(CustomSensor {
        name: "Board".into(),
        kind: SensorKind::BoardTemperature { input: 1 },
    });
    cfg.sensors.push(CustomSensor {
        name: "Adjusted".into(),
        kind: SensorKind::Offset {
            source: "Board".into(),
            degrees: 3.,
            proportional: false,
        },
    });
    cfg.profiles[0].sensor = "Adjusted".into();
    cfg.validate_for_board(Some(board)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Configurations::new(dir.path().into());
    store.initialize(&cfg).unwrap();
    let mut app = FanApp::new(
        cfg.clone(),
        false,
        None,
        Box::new(crate::demo::DemoStatus::new(cfg.clone())),
        None,
    )
    .with_configurations(Some(store), Name::default());
    let mut s = block(&cfg);
    s.set_board(board.name, board.headers.len());
    s.unix_ms = crate::logic::unix_now_ms();
    app.step_for_test(Some(s), s.unix_ms);
    app.configurations.as_mut().unwrap().revision = cfg.revision();
    app.saved = cfg;
    assert_eq!(app.tune_ready().map(|b| b.name), Ok(board.name));
    s.sensors[1].value = f32::NAN;
    // A finite last sample on the dependent alone is insufficient.
    assert!(!measure::inputs_valid(&app.saved, &s));
    s.sensors[2].value = 100.;
    app.status = Some(s);
    assert!(app.tune_ready().is_err());
    s.sensors[1].value = 45.;
    assert!(!measure::inputs_valid(&app.saved, &s));
}

#[test]
fn saving_an_edit_does_not_add_spare_channels_or_reorder_the_file() {
    let (dir, store, mut app) = fixture();
    let mut sparse = Config::example();
    sparse.channels.retain(|c| c.profile.is_some());
    sparse.channels.reverse();
    store.save(&Name::default(), &sparse, false).unwrap();
    assert!(app.poll_configurations());
    let mut s = block(&sparse);
    s.unix_ms = crate::logic::unix_now_ms();
    app.step_for_test(Some(s), s.unix_ms);
    app.tune_action(TuneAction::Open);
    let session = &mut app.configurations.as_mut().unwrap().tuning;
    session.round.results = simulate(&sparse).results;
    session.round.complete = true;
    let (id, _) = proposal::prompt(&session.round, &app.saved, BOARD);
    session.trial = Some(id.clone());
    session.review(&reply(&id), &app.saved, BOARD).unwrap();
    app.tune_action(TuneAction::Save(0));
    let saved = store
        .load(&Name::parse("AI Silent 1").unwrap(), Some(BOARD))
        .unwrap();
    sparse.profiles[0].speed_profile[2].1 = 36;
    assert_eq!(saved.channels, sparse.channels);
    assert_eq!(saved, sparse);
    drop(dir);
}

#[test]
fn run_preflight_preserves_results_when_cpu_is_missing_or_over_a_chosen_limit() {
    let (_dir, store, mut app) = fixture();
    let mut cfg = Config::generic();
    for p in &mut cfg.profiles {
        p.sensor = fanctl_core::config::SOURCE_GPU_CORE.into();
    }
    cfg.sensors.clear();
    store.save(&Name::default(), &cfg, false).unwrap();
    assert!(app.poll_configurations());
    app.tuning_shot(false);
    assert!(app.tune_enabled(TuneAction::Run));
    for (cpu, gpu, limited) in [
        (f32::NAN, 40., false),
        (95., 40., true),
        (40., 85., true),
        (100., 90., false),
    ] {
        let status = app.status.as_mut().unwrap();
        status.cpu_package = cpu;
        status.gpu_core = gpu;
        app.settings.prefs.tuning = Options::default();
        // Heat alone never blocks a run, or copying the finished one.
        assert_eq!(app.tune_enabled(TuneAction::Run), cpu.is_finite());
        assert_eq!(app.tune_enabled(TuneAction::Copy), cpu.is_finite());
        if limited {
            app.settings.prefs.tuning.cpu_limit_c = 95;
            app.settings.prefs.tuning.gpu_limit_c = 85;
        } else if cpu.is_finite() {
            continue;
        }
        app.tune_action(TuneAction::Run);
        let session = &app.configurations.as_ref().unwrap().tuning;
        assert!(session.round.ready());
        assert_eq!(session.error.is_some(), limited);
        assert!(!app.tuning_recording());
    }
}

#[test]
fn a_cpu_held_at_its_limit_keeps_recording_unless_the_user_set_a_stop_limit() {
    let cfg = Config::example();
    let mut s = block(&cfg);
    let tasks = || [Some(Task::Idle), None, Some(Task::Native), None, None];
    let mut results = Results::default();
    let mut run = Recording::<Fake>::new(&s, &cfg, tasks(), Options::default());
    (s.tick, s.unix_ms, s.cpu_package, s.gpu_core) = (1, 1000, 100., 90.);
    assert_eq!(run.push(&s, &cfg, BOARD, &mut results), Ok(false));
    for (cpu_limit_c, gpu_limit_c) in [(100, 0), (0, 90)] {
        let options = Options {
            cpu_limit_c,
            gpu_limit_c,
            ..Options::default()
        };
        let mut run = Recording::<Fake>::new(&s, &cfg, tasks(), options);
        s.tick += 1;
        assert!(run.push(&s, &cfg, BOARD, &mut results).is_err());
    }
}

#[test]
fn a_real_100_degree_reading_is_told_apart_from_a_missing_one() {
    use fanctl_core::config::{
        CustomSensor, MixFunction, SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE, SensorKind,
    };
    let cpu = || SOURCE_CPU_PACKAGE.to_owned();
    let mix = |mix_function| SensorKind::Mix {
        mix_function,
        sources: vec![cpu(), SOURCE_GPU_CORE.into()],
    };
    // (sensor, CPU, GPU) whose true value is 100 °C.
    let real = [
        (mix(MixFunction::Max), 100., 60.),
        (mix(MixFunction::Min), 100., 104.),
        (mix(MixFunction::Delta), 130., 30.),
        (mix(MixFunction::Subtract), 140., 40.),
        (
            SensorKind::ExponentialMovingAvg {
                source: cpu(),
                time_window_seconds: 10,
            },
            100.,
            60.,
        ),
        (
            SensorKind::Offset {
                source: cpu(),
                degrees: 25.,
                proportional: true,
            },
            80.,
            60.,
        ),
        (mix(MixFunction::Avg), 105., 95.),
        (mix(MixFunction::Sum), 55., 45.),
        (
            SensorKind::TimeAverage {
                source: cpu(),
                time_window_seconds: 10,
            },
            100.,
            60.,
        ),
        (
            SensorKind::Offset {
                source: cpu(),
                degrees: 5.,
                proportional: false,
            },
            95.,
            60.,
        ),
    ];
    for (kind, cpu, gpu) in real {
        let mut cfg = Config::generic();
        cfg.sensors = vec![CustomSensor {
            name: "Derived".into(),
            kind,
        }];
        for p in &mut cfg.profiles {
            p.sensor = "Derived".into();
        }
        let mut s = block(&cfg);
        s.sensors[0].value = 100.;
        (s.cpu_package, s.gpu_core) = (cpu, gpu);
        assert!(measure::inputs_valid(&cfg, &s), "{:?}", cfg.sensors[0]);
        // The engine's stand-in while a source has only just come back.
        (s.cpu_package, s.gpu_core) = (50., 40.);
        assert!(!measure::inputs_valid(&cfg, &s), "{:?}", cfg.sensors[0]);
        s.cpu_package = f32::NAN;
        assert!(!measure::inputs_valid(&cfg, &s), "{:?}", cfg.sensors[0]);
    }
}

#[test]
fn chosen_timing_and_loads_drive_the_suite_and_its_estimate() {
    let cfg = Config::example();
    let mut s = block(&cfg);
    let options = Options {
        rust_build: false,
        gpu_render: false,
        combined: false,
        warmup_seconds: 30,
        measure_seconds: 60,
        cooldown_seconds: 15,
        ..Options::default()
    };
    assert_eq!(Options::default().suite_minutes(), 22);
    assert_eq!(options.suite_minutes(), 4); // 195 s
    let tasks = workload::plan(true, &options);
    assert!(tasks[0].is_some() && tasks[2].is_some());
    assert!(tasks[1].is_none() && tasks[3].is_none() && tasks[4].is_none());
    let mut run = Recording::<Fake>::new(&s, &cfg, tasks, options);
    assert_eq!(run.skipped[1], Some(options::OFF));
    let mut round = Round::default();
    for second in 1..=195 {
        s.tick = second;
        s.unix_ms = second * 1000;
        let done = run.push(&s, &cfg, BOARD, &mut round.results).unwrap();
        assert_eq!(done, second == 195, "{second}");
    }
    round.complete = true;
    assert!(round.ready());
    let data = serde_json::to_value(round.results[2].as_ref().unwrap()).unwrap();
    assert_eq!(data["warmup_seconds"], 30);
    assert_eq!(data["seconds"], 60);
}

#[test]
fn options_are_saved_locked_while_recording_and_keep_one_load() {
    let (dir, _store, mut app) = fixture();
    let path = dir.path().join("window.toml");
    app.settings.path = Some(path.clone());
    app.tuning_shot(false);
    assert!(!app.tune_enabled(TuneAction::Load(1)), "only on its view");
    app.tuning_options_shot();
    assert!(!app.tune_enabled(TuneAction::Run));
    assert!(!app.tune_enabled(TuneAction::Defaults));
    assert!(!app.tune_enabled(TuneAction::Load(0)), "idle always runs");
    for i in [1, 3, 4] {
        app.tune_action(TuneAction::Load(i));
    }
    assert!(!app.tune_enabled(TuneAction::Load(2)), "the last load");
    app.tune_action(TuneAction::More(1));
    assert!(!app.tune_enabled(TuneAction::More(3)), "a limit starts off");
    app.tune_action(TuneAction::Less(3));
    app.tune_action(TuneAction::Less(3));
    let saved = crate::window_settings::Preferences::load(&path).tuning;
    assert_eq!(saved, app.settings.prefs.tuning);
    assert!(saved.cpu_render && !saved.rust_build && !saved.gpu_render && !saved.combined);
    assert_eq!((saved.measure_seconds, saved.cpu_limit_c), (210, 100));
    app.tune_action(TuneAction::More(3));
    app.tune_action(TuneAction::More(3));
    assert_eq!(app.settings.prefs.tuning.cpu_limit_c, 0);
    app.tune_action(TuneAction::Defaults);
    assert_eq!(app.settings.prefs.tuning, Options::default());

    // Back returns to the results, which an option change leaves alone.
    let session = &mut app.configurations.as_mut().unwrap().tuning;
    session.back();
    assert!(session.open && !session.options && session.round.ready());
    session.recording = Some(Recording::new(
        app.status.as_ref().unwrap(),
        &app.saved,
        [Some(Task::Idle), None, None, None, None],
        Options::default(),
    ));
    assert!(!app.tune_enabled(TuneAction::Options));
}

#[test]
fn dual_purpose_headers_keep_their_physical_role_even_in_case_fan_mode() {
    let board = &fanctl_core::board::BOARDS[1];
    let mut cfg = Config::generic_for(board);
    for c in &mut cfg.channels {
        if board.headers[c.index as usize].role == fanctl_core::board::HeaderRole::FanOrPump {
            c.case_fan = true;
            c.profile = Some("Case".into());
            c.min_duty = 30;
        }
    }
    cfg.validate_for_board(Some(board)).unwrap();
    let (_, prompt) = proposal::prompt(&Round::default(), &cfg, board);
    let data: serde_json::Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let profile = data["curves"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == 2)
        .unwrap();
    let headers = profile["headers"].as_array().unwrap();
    assert_eq!(headers.len(), 2);
    for h in headers {
        assert_eq!(h["role"], "System");
        assert_eq!(h["board_role"], "FanOrPump");
    }
    assert!(
        profile["points"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p[3].is_null())
    );
}

/// One engine tick later, through the app as the window's timer drives it.
fn feed(app: &mut FanApp, s: &mut StatusBlock, change: &dyn Fn(&mut StatusBlock)) {
    s.tick += 1;
    s.unix_ms += 1000;
    let mut now = *s;
    change(&mut now);
    app.status = Some(now);
    app.tick_tuning();
}

fn record_idle(app: &mut FanApp) -> StatusBlock {
    let s = app.status.unwrap();
    app.configurations.as_mut().unwrap().tuning.recording = Some(Recording::new(
        &s,
        &app.saved,
        [Some(Task::Idle), None, None, None, None],
        Options::default(),
    ));
    s
}

fn failed_snapshot(s: &mut StatusBlock) {
    for c in &mut s.channels {
        c.rpm_valid = 0;
        c.manual = 2;
    }
}

#[test]
fn brief_missing_readings_drop_samples_and_longer_gaps_stop() {
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    let gaps: [&dyn Fn(&mut StatusBlock); 4] = [
        &|s| s.cpu_package = f32::NAN,
        &|s| s.gpu_core = f32::NAN,
        &|s| s.sensors[0].value = f32::NAN,
        &failed_snapshot,
    ];
    let clean = app.status;
    for (i, gap) in gaps.into_iter().enumerate() {
        app.status = clean;
        let mut s = record_idle(&mut app);
        for _ in 0..3 {
            feed(&mut app, &mut s, gap);
            assert!(app.tuning_recording(), "{i}");
        }
        feed(&mut app, &mut s, &|_| {});
        for _ in 0..3 {
            feed(&mut app, &mut s, gap);
            assert!(
                app.tuning_recording(),
                "{i}: a good reading restarts the count"
            );
        }
        feed(&mut app, &mut s, gap);
        assert!(!app.tuning_recording(), "{i}");
        assert!(app.configurations.as_ref().unwrap().tuning.error.is_some());
    }
}

#[test]
fn a_gpu_worker_restart_is_a_gap_and_other_warnings_stop_at_once() {
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    let clean = app.status;
    let lost = |s: &mut StatusBlock| {
        s.gpu_core = f32::NAN;
        s.set_message("NVIDIA fan control: GPU worker lost; waiting for recovery");
    };
    app.saved.nvidia_profile = Some("CPU".into());
    let mut s = record_idle(&mut app);
    for _ in 0..3 {
        feed(&mut app, &mut s, &lost);
        assert!(app.tuning_recording());
    }
    feed(&mut app, &mut s, &|_| {});
    assert!(app.tuning_recording());
    for _ in 0..4 {
        feed(&mut app, &mut s, &lost);
    }
    assert!(!app.tuning_recording());

    app.status = clean;
    let mut s = record_idle(&mut app);
    feed(&mut app, &mut s, &|s| {
        s.set_message("writing CPU_FAN failed")
    });
    assert!(!app.tuning_recording());
    // Without NVIDIA control the same text is no part of a brief gap.
    app.saved.nvidia_profile = None;
    app.status = clean;
    let mut s = record_idle(&mut app);
    feed(&mut app, &mut s, &lost);
    assert!(!app.tuning_recording());
}

#[test]
fn slow_polls_survive_one_missed_tick_and_the_engine_recovery_after_it() {
    for (poll, tolerated) in [(500, 7), (1000, 3), (2000, 2), (3500, 2), (5000, 2)] {
        let mut cfg = Config::example();
        cfg.poll_interval_ms = poll;
        let mut s = block(&cfg);
        let mut run = Recording::<Fake>::new(
            &s,
            &cfg,
            [Some(Task::Idle), None, Some(Task::Native), None, None],
            Options::default(),
        );
        let mut results = Results::default();
        s.cpu_package = f32::NAN;
        for missed in 1..=tolerated + 1 {
            s.tick += 1;
            s.unix_ms += u64::from(poll);
            let result = run.push(&s, &cfg, BOARD, &mut results);
            assert_eq!(
                result.is_ok(),
                missed <= tolerated,
                "{poll} ms, {missed} missed"
            );
        }
    }
}

#[test]
fn a_measurement_with_too_many_dropped_samples_is_refused() {
    for (every, accepted) in [(10, true), (2, false)] {
        let cfg = Config::example();
        let mut s = block(&cfg);
        let mut run = Recording::<Fake>::new(
            &s,
            &cfg,
            [Some(Task::Idle), None, Some(Task::Native), None, None],
            Options::default(),
        );
        let mut results = Results::default();
        let mut outcome = Ok(false);
        for n in 1..=245 {
            s.tick = n;
            s.unix_ms = n * 1000;
            s.cpu_package = if n % every == 1 { f32::NAN } else { 45. };
            outcome = run.push(&s, &cfg, BOARD, &mut results);
            if outcome.is_err() {
                break;
            }
        }
        assert_eq!(outcome.is_ok(), accepted, "{outcome:?}");
        assert_eq!(results[0].is_some(), accepted);
    }
}

fn all_tasks() -> [Option<Task>; 5] {
    [
        Some(Task::Idle),
        Some(Task::Rust("fake".into())),
        Some(Task::Render("fake".into(), "CPU")),
        Some(Task::Render("fake".into(), "GPU")),
        Some(Task::Render("fake".into(), "MIXED")),
    ]
}

/// Runs a whole suite with temperatures chosen from the load and whether it is cooling.
fn limited_suite(cpu: impl Fn(usize, bool) -> f32) -> (Results, [Option<&'static str>; 5], u64) {
    let cfg = Config::example();
    let mut s = block(&cfg);
    let options = Options {
        cpu_limit_c: 90,
        warmup_seconds: 30,
        measure_seconds: 60,
        ..Options::default()
    };
    let mut run = Recording::<Fake>::new(&s, &cfg, all_tasks(), options);
    let mut results = Results::default();
    for n in 1..5000 {
        s.tick = n;
        s.unix_ms = n * 1000;
        s.cpu_package = cpu(run.load, run.cooling);
        if run.push(&s, &cfg, BOARD, &mut results).unwrap() {
            return (results, run.skipped, n);
        }
    }
    panic!("the suite never ended");
}

#[test]
fn a_stop_limit_ends_only_the_load_that_reached_it() {
    let (results, skipped, _) =
        limited_suite(|load, cooling| if load == 2 && !cooling { 91. } else { 60. });
    assert_eq!(
        results.each_ref().map(Option::is_some),
        [true, true, false, true, true]
    );
    assert_eq!(
        skipped,
        [None, None, Some("Stopped at your limit"), None, None]
    );
}

#[test]
fn a_cpu_that_stays_at_the_limit_ends_the_suite_after_a_bounded_wait() {
    let (results, skipped, seconds) = limited_suite(|load, _| if load < 2 { 60. } else { 91. });
    // Load 2 never starts: the reading is still at the limit when its turn comes.
    assert_eq!(
        results.each_ref().map(Option::is_some),
        [true, true, false, false, false]
    );
    assert!(
        skipped[2..]
            .iter()
            .all(|s| *s == Some("Not started: at your limit"))
    );
    assert!(seconds < 90 * 2 + 30 * 2 + 310, "{seconds}");
}

#[test]
fn stop_thresholds_below_the_minimum_leave_the_curve_editable_and_hot_points_only_rise() {
    use serde_json::{Value, json};
    let mut cfg = Config::example();
    cfg.profiles[2].speed_profile = vec![
        (20., 30),
        (50., 30),
        (60., 35),
        (70., 45),
        (78., 58),
        (85., 75),
        (92., 100),
    ];
    cfg.channels[5].profile = Some("Case".into());
    cfg.channels[5].min_duty = 30;
    cfg.channels[3].start_duty = 45;
    let ranges = |stop| {
        let mut cfg = cfg.clone();
        cfg.channels[3].stop_duty = stop;
        cfg.validate_for_board(Some(BOARD)).unwrap();
        let (_, text) = proposal::prompt(&Round::default(), &cfg, BOARD);
        let data: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        let points = data["curves"][2]["points"].as_array().unwrap().clone();
        points.into_iter().map(|p| p[3].clone()).collect::<Vec<_>>()
    };
    let open = json!([
        [30, 35],
        [30, 35],
        [30, 40],
        [45, 50],
        [58, 63],
        [75, 80],
        null
    ]);
    assert_eq!(json!(ranges(19)), open);
    assert_eq!(json!(ranges(0)), open);
    for stop in [30, 31, 45] {
        assert!(ranges(stop).iter().all(Value::is_null), "{stop}");
    }
}

#[test]
fn file_and_board_sensors_report_a_real_100_and_a_missing_value_apart() {
    use fanctl_core::config::{CustomSensor, SensorKind};
    for kind in [
        SensorKind::File { slot: 1 },
        SensorKind::BoardTemperature { input: 1 },
    ] {
        let mut cfg = Config::generic();
        cfg.sensors = vec![CustomSensor {
            name: "Raw".into(),
            kind,
        }];
        for p in &mut cfg.profiles {
            p.sensor = "Raw".into();
        }
        let mut s = block(&cfg);
        s.sensors[0].value = 100.;
        assert!(measure::inputs_valid(&cfg, &s), "{:?}", cfg.sensors[0]);
        s.sensors[0].value = f32::NAN;
        assert!(!measure::inputs_valid(&cfg, &s), "{:?}", cfg.sensors[0]);
    }
}

#[test]
fn a_file_sensor_gap_is_bridged_although_the_engine_reports_it() {
    use fanctl_core::config::SensorKind;
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    app.saved.sensors[0].kind = SensorKind::File { slot: 1 };
    let mut s = record_idle(&mut app);
    let gap = |s: &mut StatusBlock| {
        s.sensors[0].value = f32::NAN;
        s.set_message("File sensor unavailable or stale. Dependent curves request full duty.");
    };
    for missed in 1..=4 {
        feed(&mut app, &mut s, &gap);
        assert_eq!(app.tuning_recording(), missed < 4, "{missed}");
    }
}

#[test]
fn gap_warnings_match_the_text_the_engine_publishes() {
    let daemon = include_str!("../../../../../fanctld/src/daemon.rs");
    assert!(daemon.contains(&format!("format!(\"{}{{e}}\")", measure::GPU_WARNING)));
    assert!(daemon.contains(&format!("set_message(\"{}", measure::FILE_WARNING)));
}

#[test]
fn the_worker_gets_the_whole_phase_and_a_margin_as_its_time_limit() {
    use std::time::Duration;
    thread_local!(static LIMIT: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) });
    struct Timed;
    impl Runner for Timed {
        fn start(_: Task, limit: Duration) -> Option<Self> {
            LIMIT.set(limit);
            Some(Self)
        }
        fn progress(&mut self) -> Option<u64> {
            Some(1)
        }
    }
    let cfg = Config::example();
    for (warmup_seconds, measure_seconds) in [(60, 180), (0, 60), (600, 900)] {
        let options = Options {
            warmup_seconds,
            measure_seconds,
            cooldown_seconds: 0,
            ..Options::default()
        };
        let mut s = block(&cfg);
        let tasks = [Some(Task::Idle), None, Some(Task::Native), None, None];
        let mut run = Recording::<Timed>::new(&s, &cfg, tasks, options);
        let mut results = Results::default();
        LIMIT.set(Duration::ZERO);
        for n in 1..=options.phase_seconds() + 1 {
            assert_eq!(LIMIT.get(), Duration::ZERO);
            s.tick = n;
            s.unix_ms = n * 1000;
            run.push(&s, &cfg, BOARD, &mut results).unwrap();
        }
        assert_eq!(LIMIT.get().as_secs(), options.phase_seconds() + 30);
    }
}

fn session(app: &mut FanApp) -> &mut Session {
    &mut app.configurations.as_mut().unwrap().tuning
}

fn begin(app: &mut FanApp, tasks: [Option<Task>; 5]) -> Result<(), &'static str> {
    let (s, cfg, options) = (
        app.status.unwrap(),
        app.saved.clone(),
        app.settings.prefs.tuning,
    );
    session(app).begin(&s, &cfg, tasks, options)
}

#[test]
fn a_repeat_must_use_the_source_loads_times_and_tools() {
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    let source = Options {
        cooldown_seconds: 45,
        ..Options::default()
    };
    let s = session(&mut app);
    s.round.options = source;
    s.round.results[0].as_mut().unwrap().noise = "Loud";
    s.round.parent = Some(Parent {
        name: "Default".into(),
        options: source,
        results: s.round.results.clone(),
        edits: vec![],
    });
    assert!(s.round.ready());
    for change in [
        |o: &mut Options| o.measure_seconds = 60,
        |o: &mut Options| o.warmup_seconds = 0,
        |o: &mut Options| o.cooldown_seconds = 30,
        |o: &mut Options| o.rust_build = false,
    ] {
        // A finished run that measured something else is no repeat.
        let mut other = source;
        change(&mut other);
        session(&mut app).round.options = other;
        assert!(!session(&mut app).round.ready());
        session(&mut app).round.options = source;

        app.settings.prefs.tuning = other;
        app.settings.prefs.tuning.cpu_limit_c = 95;
        app.tune_action(TuneAction::Run);
        assert!(!app.tuning_recording());
        assert!(session(&mut app).error.is_some());
        assert!(begin(&mut app, all_tasks()).is_err());
        assert!(session(&mut app).round.ready(), "the results are untouched");

        app.tune_action(TuneAction::Match);
        let limited = Options {
            cpu_limit_c: 95,
            ..source
        };
        assert_eq!(app.settings.prefs.tuning, limited, "stop limits are kept");
        assert!(!app.tune_enabled(TuneAction::Match));
    }
    for i in 1..5 {
        let mut tasks = all_tasks();
        tasks[i] = None;
        let error = begin(&mut app, tasks).unwrap_err();
        assert!(error.contains("previous run"), "{error}");
        assert!(session(&mut app).round.ready());
    }
    let mut tasks = all_tasks();
    tasks[2] = Some(Task::Native);
    assert!(begin(&mut app, tasks).is_err(), "another renderer");
    assert_eq!(begin(&mut app, all_tasks()), Ok(()));
    let round = &session(&mut app).round;
    assert!(round.options.differs(&source).is_none() && round.parent.is_some());

    let cfg = app.saved.clone();
    session(&mut app).abandon();
    let (_, prompt) = proposal::prompt(&session(&mut app).round, &cfg, BOARD);
    assert_eq!(prompt.matches("\"cooldown_seconds\":45").count(), 2);
}

#[test]
fn old_results_and_the_power_request_survive_exactly_until_the_suite_ends() {
    let held = || awake::HELD.get();
    let (_dir, _store, mut app) = fixture();
    app.tuning_shot(false);
    let options = Options {
        measure_seconds: 240,
        ..Options::default()
    };
    let s = session(&mut app);
    s.round.options = options;
    s.round.skipped[1] = Some("Stable rustc not found");
    s.round.results[4].as_mut().unwrap().noise = "Loud";
    s.trial = Some("kept".into());
    let key = s.round.key.clone();
    let clean = app.status;
    let restored = |app: &mut FanApp| {
        assert_eq!(held(), 0);
        let s = session(app);
        assert!(s.recording.is_none() && s.before.is_none());
        s.select(key.clone());
        assert!(s.round.ready());
        assert_eq!(s.round.options, options);
        assert_eq!(s.round.skipped[1], Some("Stable rustc not found"));
        assert_eq!(s.round.results[4].as_ref().unwrap().noise, "Loud");
    };
    for end in 0..5 {
        app.status = clean;
        begin(&mut app, all_tasks()).unwrap();
        assert_eq!(held(), 1);
        assert!(session(&mut app).round.results[0].is_none());
        let mut s = clean.unwrap();
        feed(&mut app, &mut s, &|_| {});
        assert!(app.tuning_recording());
        match end {
            0 => app.tune_action(TuneAction::Cancel),
            1 => feed(&mut app, &mut s, &|s| s.pid += 1),
            2 => session(&mut app).select(("Other".into(), 1, BOARD.name)),
            3 => session(&mut app).back(),
            _ => app.close_configurations(),
        }
        if end < 2 {
            assert_eq!(session(&mut app).trial.as_deref(), Some("kept"));
        }
        restored(&mut app);
        app.open_configurations_for_test();
        session(&mut app).open = true;
    }

    // A completed suite replaces them.
    app.status = clean;
    app.settings.prefs.tuning = Options::default();
    begin(&mut app, [Some(Task::Idle), None, None, None, None]).unwrap();
    let mut s = clean.unwrap();
    for _ in 0..240 {
        assert_eq!(held(), 1);
        feed(&mut app, &mut s, &|_| {});
    }
    let done = session(&mut app);
    assert!(done.recording.is_none() && done.round.complete && done.before.is_none());
    assert!(done.round.results[4].is_none() && done.trial.is_none());
    assert_eq!(held(), 0);

    // Closing the window drops the whole app while it records.
    app.status = clean;
    begin(&mut app, all_tasks()).unwrap();
    assert_eq!(held(), 1);
    drop(app);
    assert_eq!(held(), 0);
}

#[test]
fn a_stop_threshold_below_the_minimum_never_changes_a_duty() {
    use fanctl_core::config::{Curve, SOURCE_CPU_PACKAGE};
    use fanctl_engine::{Engine, Inputs};
    let mut cfg = Config::example();
    let case = &mut cfg.profiles[2];
    case.sensor = SOURCE_CPU_PACKAGE.into();
    case.speed_profile = vec![(20., 0), (50., 12), (60., 25), (70., 45), (90., 100)];
    cfg.channels[2].start_duty = 45;
    for curve in [Curve::Graph, Curve::Linear] {
        cfg.profiles[2].curve = curve;
        let duties = |stop: u8| {
            let mut cfg = cfg.clone();
            cfg.channels[2].stop_duty = stop;
            let mut engine = Engine::new(&cfg);
            (0..900)
                .map(|t: i32| {
                    let temp = 20 + (t % 140 - 70).abs();
                    let inputs = Inputs {
                        cpu_package: Some(temp as f32),
                        gpu_core: Some(40.),
                    };
                    engine.tick(f64::from(t), &inputs).channels[2].applied_duty
                })
                .collect::<Vec<_>>()
        };
        let plain = duties(0);
        for stop in 1..30 {
            assert_eq!(duties(stop), plain, "{stop}");
        }
        assert_ne!(duties(44), plain, "a threshold above the minimum does act");
    }
}

#[test]
fn an_impossible_goal_is_explained_from_the_ranges_and_fits_the_window() {
    use mdshared_ui::gfx::{Face, Gfx, Painter};
    let note = |cfg: &Config| {
        let note = proposal::note(cfg, BOARD);
        let (_, text) = proposal::prompt(&Round::default(), cfg, BOARD);
        let data: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        let ranges: Vec<_> = data["curves"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["points"].as_array().unwrap())
            .filter(|p| !p[3].is_null())
            .collect();
        let lower = ranges.iter().any(|p| p[3][0].as_u64() < p[2].as_u64());
        assert_eq!(note.is_none(), lower);
        if let Some(note) = &note {
            assert!(text.contains(note.as_str()), "the prompt says the same");
            assert_eq!(note.contains("or raised"), ranges.is_empty());
        }
        note
    };
    let mut cfg = Config::example();
    assert_eq!(note(&cfg), None);
    for p in &mut cfg.profiles {
        p.speed_profile = vec![(20., 30), (60., 30), (80., 55), (90., 100)];
    }
    let at_minimum = note(&cfg).unwrap();
    assert!(at_minimum.contains("fan minimum") && at_minimum.contains("75 °C"));
    for c in &mut cfg.channels {
        c.stop_duty = 60;
    }
    let stops = note(&cfg).unwrap();
    assert!(stops.contains("may stop"), "{stops}");

    let mut bmp = mdshared_text::Bitmap::new(8, 8);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
    let longest = "No curve point can be lowered or raised: curves that fall as temperature rises are locked; only Graph and Linear curves can change.";
    for text in [&at_minimum, &stops, longest] {
        let text = format!("{text} Copy sends nothing online.");
        assert!(
            p.paragraph_height(Face::Ui, 12.5, 572., &text) <= 52.,
            "{text}"
        );
    }
    let intro = "Workloads differ from the previous run.";
    assert!(p.paragraph_height(Face::Ui, 13., 572. - 268., intro) <= 20.);
}
