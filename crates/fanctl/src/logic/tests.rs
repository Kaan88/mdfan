//! The tests of the window's pure logic. Every rule is stated by its test's name.

use fanctl_core::config::{
    Channel, Config, CustomSensor, Function, FunctionKind, MixFunction, SensorKind,
    SOURCE_GPU_CORE,
};
use fanctl_core::status::{
    ChannelStatus, EngineState, SensorValue, StatusBlock, MAX_SENSORS, NAME_LEN, TEXT_LEN,
    write_padded,
};
use mdshared_ui::controls::display::StatusTone;
use mdshared_ui::infobar::{ActionKind, Severity};

use super::*;
use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

const PLOT: Rect = Rect::new(50.0, 10.0, 200.0, 100.0);
/// A wall clock far from the epoch, so "long ago" is never confused with "never".
const NOW: u64 = 1_700_000_000_000;
const NO_WATCH: [Watch; 2] = [Watch { last: None }, Watch { last: None }];

fn chan(rpm: u16, pwm: u8, manual: u8, controlled: u8, target: f32, applied: f32) -> ChannelStatus {
    ChannelStatus {
        rpm,
        pwm_raw: pwm,
        manual,
        controlled,
        identify: 0,
        stalled: 0,
        rpm_valid: 1,
        target_duty: target,
        applied_duty: applied,
    }
}

fn idle() -> ChannelStatus {
    chan(0, 0, 0, 0, f32::NAN, f32::NAN)
}

fn with_sensor(block: &mut StatusBlock, i: usize, name: &str, value: f32) {
    let mut padded = [0u8; NAME_LEN];
    write_padded(&mut padded, name);
    block.sensors[i] = SensorValue { name: padded, value };
    block.sensor_count = block.sensor_count.max(i as u32 + 1);
}

/// A running engine's tick, now, reading both temperatures.
fn running(now: u64) -> StatusBlock {
    let mut block = StatusBlock {
        state: EngineState::Running as u32,
        unix_ms: now,
        cpu_package: 57.7,
        gpu_core: 70.3,
        ..StatusBlock::default()
    };
    block.set_board(TEST_BOARD.name, TEST_BOARD.headers.len());
    block
}

/// A running engine on the example config: its three sensors and five driven headers.
fn example_block(now: u64) -> StatusBlock {
    let mut block = running(now);
    with_sensor(&mut block, 0, "CPU Avg", 56.2);
    with_sensor(&mut block, 1, "GPU Avg", 68.7);
    with_sensor(&mut block, 2, "Case Temp", 68.7);
    for (i, duty) in [26.0, 60.0, 44.0, 44.0, 44.0, 0.0, 0.0, 0.0].into_iter().enumerate() {
        block.channels[i] = if duty > 0.0 {
            let rpm: u16 = [948, 1327, 1110, 0, 0, 0, 0, 0][i];
            chan(rpm, (duty * 2.55) as u8, 1, 1, duty, duty)
        } else {
            idle()
        };
    }
    block
}

fn live<'a>(
    config: &'a Config,
    status: Option<&'a StatusBlock>,
    view: &'a EngineView,
    watch: &'a [Watch; 2],
) -> Live<'a> {
    Live {
        config,
        headers: TEST_BOARD.headers,
        status,
        view,
        watch,
        now_ms: NOW,
        start_error: None,
        starting: false,
        pausing: false,
        resuming: false,
        unconfirmed: false,
        hand_back: None,
    }
}

fn watching(cpu: Option<(f32, u64)>, gpu: Option<(f32, u64)>) -> [Watch; 2] {
    let mut watch = NO_WATCH;
    if let Some((value, at)) = cpu {
        watch[0].observe(value, at);
    }
    if let Some((value, at)) = gpu {
        watch[1].observe(value, at);
    }
    watch
}

fn standard(deviance_down: Option<f32>, delay_down: Option<u8>) -> Function {
    Function {
        step_size_min: 1,
        step_size_max: 4,
        step_size_min_decreasing: 1,
        step_size_max_decreasing: 2,
        threshold_hopping: true,
        bypass_min_at_extremes: false,
        kind: FunctionKind::Standard {
            deviance: Some(2.0),
            only_downward: Some(false),
            response_delay: Some(3),
            deviance_decreasing: deviance_down,
            response_delay_decreasing: delay_down,
            ignore_hysteresis_at_limits: None,
        },
    }
}

// ---- text -------------------------------------------------------------------------------------

#[test]
fn missing_values_show_a_dash() {
    assert_eq!(temp_text(f32::NAN), "\u{2014}");
    assert_eq!(pct_text(f32::NAN), "\u{2014}");
    assert_eq!(temp_text(45.25), "45.2 \u{b0}C");
    assert_eq!(pct_text(38.6), "39 %");
}

#[test]
fn a_duration_reads_as_a_person_says_it() {
    assert_eq!(ago_text(42_000), "42 s");
    assert_eq!(ago_text(999), "0 s");
    assert_eq!(ago_text(180_000), "3 min");
    assert_eq!(ago_text(7_200_000), "2 h");
}

#[test]
fn names_are_listed_with_an_and_before_the_last() {
    assert_eq!(join_names(&[]), "");
    assert_eq!(join_names(&["Rear"]), "Rear");
    assert_eq!(join_names(&["Rear", "Top"]), "Rear and Top");
    assert_eq!(
        join_names(&["Rear", "Front", "Top", "Side"]),
        "Rear, Front, Top, and Side"
    );
}

#[test]
fn the_poll_interval_is_said_in_seconds_when_it_can_be() {
    assert_eq!(poll_text(1000), "polling every 1 s");
    assert_eq!(poll_text(5000), "polling every 5 s");
    assert_eq!(poll_text(500), "polling every 500 ms");
}

// ---- the engine state -------------------------------------------------------------------------

#[test]
fn the_view_names_each_state_and_keeps_its_message() {
    let mut block = running(NOW);
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Running);
    block.state = EngineState::ConfigError as u32;
    block.set_message("line 3: expected a number");
    assert_eq!(
        engine_view(Some(&block), NOW, 1000),
        EngineView::ConfigError("line 3: expected a number".into())
    );
    block.state = EngineState::Paused as u32;
    block.set_message("Paused: every fan is on BIOS control until you resume");
    assert_eq!(
        engine_view(Some(&block), NOW, 1000),
        EngineView::Paused("Paused: every fan is on BIOS control until you resume".into())
    );
    block.state = EngineState::Starting as u32;
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Starting);
    block.state = EngineState::Failed as u32;
    block.set_message("PawnIO is not installed");
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Failed("PawnIO is not installed".into()));
    // A message is trimmed and may be empty.
    block.set_message("  ");
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Failed(String::new()));
}

#[test]
fn a_stale_or_stopped_or_absent_block_is_a_dead_engine() {
    let mut block = running(NOW);
    block.unix_ms = NOW - STALE_MS - 1;
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Off);
    // A clock that runs ahead of the engine's is as good as behind.
    block.unix_ms = NOW + STALE_MS + 1;
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Off);
    block.unix_ms = NOW - STALE_MS + 100;
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Running);
    // A block that was never ticked is no engine.
    block.unix_ms = 0;
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Off);
    // The one the engine leaves behind when it stops.
    block.unix_ms = NOW;
    block.state = EngineState::Stopped as u32;
    block.set_message("exit from the tray; every fan is on BIOS control");
    assert_eq!(engine_view(Some(&block), NOW, 1000), EngineView::Off);
    assert_eq!(
        stopped_message(Some(&block)).as_deref(),
        Some("exit from the tray; every fan is on BIOS control")
    );
    assert_eq!(engine_view(None, NOW, 1000), EngineView::Off);
    assert_eq!(stopped_message(None), None);
}

/// A window that opens on a stopped engine starts it once, unless the setting is off, the engine
/// is there in any state (a slow but fresh one included), or update work is running.
#[test]
fn a_window_starts_a_stopped_engine_once_when_it_opens() {
    let views = [
        (EngineView::Off, true),
        (EngineView::Running, false),
        (EngineView::Starting, false),
        (EngineView::Paused("paused from the tray".into()), false),
        (EngineView::Failed("PawnIO is not installed".into()), false),
        (EngineView::ConfigError("Default.toml: bad".into()), false),
    ];
    for (view, expected) in &views {
        assert_eq!(auto_start_engine(true, view, false, false), *expected, "{view:?}");
        assert!(!auto_start_engine(false, view, false, false), "setting off: {view:?}");
        assert!(!auto_start_engine(true, view, true, false), "update busy: {view:?}");
        assert!(!auto_start_engine(true, view, false, true), "already decided: {view:?}");
    }
    // The view comes from the same freshness rule as the banner: a block within the grace of a
    // slow poll is a live engine, one past it or a stopped one is not.
    let mut slow = running(NOW);
    slow.unix_ms = NOW - 12_000;
    assert!(!auto_start_engine(true, &engine_view(Some(&slow), NOW, 5000), false, false));
    assert!(auto_start_engine(true, &engine_view(Some(&slow), NOW, 1000), false, false));
    assert!(auto_start_engine(true, &engine_view(None, NOW, 1000), false, false));
}

/// The grace follows the poll interval: the config allows a 5 s poll, and a tick may be that
/// late by design, so the window must not call the engine dead between its own ticks.
#[test]
fn staleness_follows_the_poll_interval() {
    let block = running(NOW);
    // A 1 s poll keeps the old 5 s grace: 6 s old is a dead engine.
    let mut old = block;
    old.unix_ms = NOW - 6000;
    assert_eq!(engine_view(Some(&old), NOW, 1000), EngineView::Off);
    // A 5 s poll waits three of its intervals.
    assert_eq!(engine_view(Some(&old), NOW, 5000), EngineView::Running);
    let mut older = block;
    older.unix_ms = NOW - u64::from(5000u32 * 3) - 1;
    assert_eq!(engine_view(Some(&older), NOW, 5000), EngineView::Off);
    // The floor stays: a fast poll does not gain grace from its speed.
    let mut slightly = block;
    slightly.unix_ms = NOW - STALE_MS - 1;
    assert_eq!(engine_view(Some(&slightly), NOW, 500), EngineView::Off);
}

#[test]
fn only_a_controlling_engine_drives_the_fans() {
    assert!(EngineView::Running.controlling());
    assert!(EngineView::Running.alive());
    assert!(EngineView::Running.can_pause());
    assert!(EngineView::Running.reading());
    assert!(!EngineView::Running.can_resume());
    assert!(EngineView::ConfigError(String::new()).controlling());
    let paused = EngineView::Paused(String::new());
    assert!(!paused.controlling());
    assert!(paused.alive());
    assert!(paused.can_resume());
    assert!(!paused.can_pause());
    assert!(EngineView::Starting.alive());
    assert!(EngineView::Starting.reading());
    // It controls nothing yet, but takes a pause: the wait after Resume can be long.
    assert!(EngineView::Starting.can_pause());
    assert!(!EngineView::Starting.controlling());
    assert!(!EngineView::Failed(String::new()).can_pause());
    assert!(!EngineView::Off.can_pause());
    assert!(EngineView::Failed(String::new()).alive());
    assert!(!EngineView::Failed(String::new()).reading(), "it could not open the hardware");
    assert!(!EngineView::Off.alive());
    assert!(!EngineView::Off.reading());
    assert!(!EngineView::Off.controlling());
}

#[test]
fn the_badge_names_the_state_and_is_absent_without_an_engine() {
    let (none, gpu) = (&[][..], &[BuiltIn::Gpu][..]);
    assert!(badge(&EngineView::Off, none).is_none());
    let running = badge(&EngineView::Running, none).unwrap();
    assert_eq!((running.label.as_str(), running.tone), ("Engine running", StatusTone::Success));
    let failsafe = badge(&EngineView::Running, gpu).unwrap();
    assert_eq!((failsafe.label.as_str(), failsafe.tone), ("Running on failsafe", StatusTone::Warning));
    assert_eq!(badge(&EngineView::ConfigError(String::new()), none).unwrap().label, "Config error");
    assert_eq!(badge(&EngineView::Paused(String::new()), none).unwrap().label, "Paused");
    assert_eq!(badge(&EngineView::Starting, none).unwrap().tone, StatusTone::Info);
    assert_eq!(badge(&EngineView::Failed(String::new()), none).unwrap().tone, StatusTone::Error);
}

// ---- the banner -------------------------------------------------------------------------------

#[test]
fn a_dead_engine_is_offered_a_start() {
    let config = Config::example();
    for hand_back in [None, Some(Ok(0)), Some(Ok(1 << 6)), Some(Err("access denied"))] {
        let live = Live { hand_back, ..live(&config, None, &EngineView::Off, &NO_WATCH) };
        let bar = banner(&live, &[]).unwrap();
        assert_eq!(bar.title, "The engine is not running");
        let action = bar.action.unwrap();
        assert_eq!(action.label, "Start the engine");
        assert_eq!(action.what, BannerAction::StartEngine);
        assert_eq!(action.what.kind(), ActionKind::Accent);
    }
}

#[test]
fn a_dead_engine_without_a_readable_hand_back_record_leaves_ownership_unconfirmed() {
    let config = Config::example();
    for hand_back in [None, Some(Err("access denied"))] {
        let live = Live { hand_back, ..live(&config, None, &EngineView::Off, &NO_WATCH) };
        let bar = banner(&live, &[]).unwrap();
        assert_eq!(bar.severity, Severity::Warning);
        assert_eq!(bar.message, "Header ownership is unconfirmed. After a forced stop, check the headers with the recovery tool.");
    }
}

#[test]
fn a_dead_engine_with_every_header_handed_back_is_calm() {
    let config = Config::example();
    let live = Live { hand_back: Some(Ok(0)), ..live(&config, None, &EngineView::Off, &NO_WATCH) };
    let bar = banner(&live, &[]).unwrap();
    assert_eq!(bar.severity, Severity::Info);
    assert_eq!(bar.title, "The engine is not running");
    assert_eq!(bar.message, "The fans are on the motherboard's own control.");
    // Starting from there: the same calm message, under the starting title.
    let bar = banner(&Live { starting: true, ..live }, &[]).unwrap();
    assert_eq!(bar.title, "Starting the engine\u{2026}");
    assert_eq!(bar.message, "The fans are on the motherboard's own control.");
}

#[test]
fn a_dead_engine_with_recorded_headers_names_them() {
    let config = Config::example();
    let mask = (1 << 3) | (1 << 6);
    let live = Live { hand_back: Some(Ok(mask)), ..live(&config, None, &EngineView::Off, &NO_WATCH) };
    let bar = banner(&live, &[]).unwrap();
    assert_eq!(bar.severity, Severity::Warning);
    assert_eq!(bar.title, "The engine is not running");
    assert_eq!(
        bar.message,
        "SYS_FAN2 and SYS_FAN5 may still be under manual control. Start the engine to hand them back, \
         or run `fanctl-poc release all` as administrator."
    );
    assert_eq!(
        recorded_message(TEST_BOARD.headers, 1 << 1),
        "PUMP_FAN may still be under manual control. Start the engine to hand it back, \
         or run `fanctl-poc release all` as administrator."
    );
    assert!(recorded_message(TEST_BOARD.headers, (1 << 7) | (1 << 9)).starts_with("SYS_FAN6 and header 9 may"));
    // While it starts, the engine is about to hand them back: the generic text, not "start it".
    let bar = banner(&Live { starting: true, ..live }, &[]).unwrap();
    assert_eq!(bar.message, "Header ownership is unconfirmed. After a forced stop, check the headers with the recovery tool.");
}

#[test]
fn the_engines_stop_message_wins_over_the_hand_back_record() {
    let config = Config::example();
    let mut block = running(NOW);
    block.state = EngineState::Stopped as u32;
    block.set_message("1 header could not be handed back; see the log");
    for hand_back in [None, Some(Ok(0)), Some(Ok(1 << 6)), Some(Err("access denied"))] {
        let live = Live { hand_back, ..live(&config, Some(&block), &EngineView::Off, &NO_WATCH) };
        let bar = banner(&live, &[]).unwrap();
        assert_eq!(bar.severity, Severity::Warning);
        assert_eq!(bar.message, "1 header could not be handed back; see the log");
    }
}

#[test]
fn a_failed_start_says_why_whatever_the_hand_back_record() {
    let config = Config::example();
    let live = Live {
        hand_back: Some(Ok(0)),
        start_error: Some("schtasks could not be started"),
        ..live(&config, None, &EngineView::Off, &NO_WATCH)
    };
    let bar = banner(&live, &[]).unwrap();
    assert_eq!((bar.severity, bar.message.as_str()), (Severity::Error, "schtasks could not be started"));
}

#[test]
fn the_banner_says_why_the_engine_last_stopped() {
    let config = Config::example();
    let mut block = running(NOW);
    block.state = EngineState::Stopped as u32;
    block.set_message("Windows is ending the session; every fan is on BIOS control");
    let status = Some(&block);
    let bar = banner(&live(&config, status, &EngineView::Off, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.message, "Windows is ending the session; every fan is on BIOS control");
}

#[test]
fn a_failed_start_shows_its_error_and_offers_to_try_again() {
    let config = Config::example();
    let mut input = live(&config, None, &EngineView::Off, &NO_WATCH);
    input.start_error = Some("schtasks could not be started: not found (os error 2)");
    let bar = banner(&input, &[]).unwrap();
    assert_eq!(bar.severity, Severity::Error);
    assert_eq!(bar.title, "The engine could not be started");
    assert_eq!(bar.message, "schtasks could not be started: not found (os error 2)");
    assert_eq!(bar.action.unwrap().what, BannerAction::StartEngine);
}

#[test]
fn a_start_under_way_is_said_and_keeps_its_button() {
    let config = Config::example();
    let mut input = live(&config, None, &EngineView::Off, &NO_WATCH);
    input.starting = true;
    let bar = banner(&input, &[]).unwrap();
    assert_eq!(bar.title, "Starting the engine\u{2026}");
    assert_eq!(bar.action.unwrap().what, BannerAction::StartEngine);
}

#[test]
fn a_paused_engine_is_offered_a_resume() {
    let config = Config::example();
    let block = running(NOW);
    let status = Some(&block);
    let view = EngineView::Paused("Paused: every fan is on BIOS control until you resume".into());
    let bar = banner(&live(&config, status, &view, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.severity, Severity::Warning);
    assert_eq!(bar.title, "Control is paused");
    assert_eq!(bar.message, "Paused: every fan is on BIOS control until you resume");
    assert_eq!(bar.action.unwrap().what, BannerAction::Resume);
    // With no message of its own, the bar still says what paused means.
    let view = EngineView::Paused(String::new());
    let bar = banner(&live(&config, status, &view, &NO_WATCH), &[]).unwrap();
    assert!(bar.message.starts_with("Every fan is on the motherboard's"));
}

#[test]
fn a_refused_config_is_an_error_that_does_not_stop_the_engine() {
    let config = Config::example();
    let block = running(NOW);
    let view = EngineView::ConfigError("line 3: expected a number.".into());
    let bar = banner(&live(&config, Some(&block), &view, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.severity, Severity::Error);
    assert_eq!(bar.title, "The config file has an error");
    assert_eq!(
        bar.message,
        "line 3: expected a number The engine keeps its last good config until the file is fixed."
    );
    assert!(bar.action.is_none());
}

#[test]
fn an_engine_that_cannot_read_the_hardware_offers_no_start() {
    let config = Config::example();
    let mut block = running(NOW);
    block.state = EngineState::Failed as u32;
    let view = EngineView::Failed("PawnIO is not installed.".into());
    let bar = banner(&live(&config, Some(&block), &view, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.severity, Severity::Error);
    assert_eq!(bar.title, "The engine could not read the hardware");
    assert_eq!(bar.message, "PawnIO is not installed.");
    assert!(bar.action.is_none());
}

#[test]
fn a_starting_engine_is_news_not_trouble() {
    let config = Config::example();
    let block = running(NOW);
    let bar = banner(&live(&config, Some(&block), &EngineView::Starting, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.severity, Severity::Info);
    assert_eq!(bar.title, "The engine is starting");
    assert_eq!(bar.message, "Waiting for the first control tick.");
    assert!(bar.action.is_none());
}

#[test]
fn a_starting_engine_shows_why_it_is_still_waiting() {
    let config = Config::example();
    let mut block = running(NOW);
    block.state = EngineState::Starting as u32;
    let why = "Checking headers recorded by an earlier process: Fan Control is running. No manual writes until then.";
    block.set_message(why);
    let bar = banner(&live(&config, Some(&block), &EngineView::Starting, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.title, "The engine is starting");
    assert_eq!(bar.message, why);
}

#[test]
fn an_unconfirmed_earlier_hand_back_is_shown_as_recovery_not_as_a_hardware_failure() {
    let config = Config::example();
    let block = running(NOW);
    let message = "Recovery needed: exit mdfan from the tray, then run `fanctl-poc release all` as administrator. No manual writes until then; retrying. Unconfirmed on BIOS control: SYS_FAN5 (the bus is busy).";
    let view = EngineView::Failed(message.into());
    let bar = banner(&live(&config, Some(&block), &view, &NO_WATCH), &[]).unwrap();
    assert_eq!(bar.severity, Severity::Error);
    assert_eq!(bar.title, "Header recovery needed");
    assert!(bar.message.contains("fanctl-poc release all"));
}

#[test]
fn a_running_engine_shows_no_banner() {
    let config = Config::example();
    let block = running(NOW);
    assert!(banner(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &[]).is_none());
}

// ---- a lost sensor ----------------------------------------------------------------------------

#[test]
fn only_a_controlling_engine_can_lose_a_sensor() {
    let mut block = running(NOW);
    block.gpu_core = f32::NAN;
    assert_eq!(missing_builtins(&EngineView::Running, Some(&block)), vec![BuiltIn::Gpu]);
    block.cpu_package = f32::NAN;
    assert_eq!(missing_builtins(&EngineView::Running, Some(&block)), vec![BuiltIn::Cpu, BuiltIn::Gpu]);
    // Waiting for the first GPU reading at start is not a loss.
    assert!(missing_builtins(&EngineView::Starting, Some(&block)).is_empty());
    assert!(missing_builtins(&EngineView::Paused(String::new()), Some(&block)).is_empty());
    assert!(missing_builtins(&EngineView::Off, Some(&block)).is_empty());
    assert!(missing_builtins(&EngineView::Running, None).is_empty());
    assert_eq!(missing_builtins(&EngineView::ConfigError(String::new()), Some(&block)).len(), 2);
}

#[test]
fn the_sensors_that_read_a_source_are_followed_through_the_chain() {
    let config = Config::example();
    // 0 CPU Avg, 1 GPU Avg, 2 Case Temp.
    assert_eq!(sensors_reading(&config, "gpu_core"), vec![1, 2]);
    assert_eq!(sensors_reading(&config, "cpu_package"), vec![0, 2]);
    assert!(sensors_reading(&config, "no such source").is_empty());
    assert!(sensor_reads(&config, 2, "gpu_core"));
    assert!(!sensor_reads(&config, 0, "gpu_core"));
    assert!(!sensor_reads(&config, 9, "gpu_core"));
}

#[test]
fn a_cycle_in_the_config_ends_the_search() {
    // The validation refuses a cycle; the search must still end.
    let sensor = |name: &str, sources: Vec<&str>| CustomSensor {
        name: name.into(),
        kind: SensorKind::Mix {
            mix_function: MixFunction::Max,
            sources: sources.into_iter().map(str::to_string).collect(),
        },
    };
    let config = Config {
        poll_interval_ms: 1000,
        nvidia_profile: None,
        sensors: vec![sensor("A", vec!["B"]), sensor("B", vec!["A"]), sensor("C", vec!["gpu_core", "A"])],
        tray_sensors: vec![],
        profiles: vec![],
        channels: vec![],
        fan_layout: Vec::new(),
    };
    assert_eq!(sensors_reading(&config, "A"), vec![0, 1, 2]);
    assert_eq!(sensors_reading(&config, "gpu_core"), vec![2]);
}

#[test]
fn a_profile_is_on_the_failsafe_when_its_sensor_reads_a_lost_reading() {
    let config = Config::example();
    // 0 CPU, 1 Pump, 2 Case.
    let (cpu, gpu) = (&[BuiltIn::Cpu][..], &[BuiltIn::Gpu][..]);
    assert_eq!(profile_lost(&config, 2, gpu), Some(BuiltIn::Gpu));
    assert_eq!(profile_lost(&config, 0, gpu), None);
    assert_eq!(profile_lost(&config, 1, gpu), None);
    // Through the mix: Case Temp reads both averages, and the Case profile reads it.
    assert_eq!(profile_lost(&config, 0, cpu), Some(BuiltIn::Cpu));
    assert_eq!(profile_lost(&config, 2, cpu), Some(BuiltIn::Cpu));
    assert_eq!(profile_lost(&config, 0, &[]), None);
    assert_eq!(profile_lost(&config, 9, cpu), None);
}

#[test]
fn the_profiles_in_use_come_in_header_order_once_each() {
    let mut config = Config::example();
    // 0 CPU, 1 Pump, 2 Case.
    assert_eq!(profiles_in_use(&config), vec![0, 1, 2]);
    // The same profiles listed out of order, and one of them twice.
    config.channels[6].profile = Some("CPU".into());
    config.channels.swap(0, 7);
    assert_eq!(profiles_in_use(&config), vec![0, 1, 2]);
    // A profile the config does not have is not in use.
    config.channels[0].profile = Some("Nope".into());
    assert_eq!(profiles_in_use(&config), vec![0, 1, 2]);
    for channel in &mut config.channels {
        channel.profile = None;
    }
    config.channels[5].profile = Some("Pump".into());
    assert_eq!(profiles_in_use(&config), vec![1]);
}

#[test]
fn the_watch_remembers_the_last_good_reading_and_how_long_ago_it_was() {
    let mut watch = Watch::default();
    assert_eq!(watch.ago_ms(NOW), None);
    watch.observe(f32::NAN, NOW);
    assert_eq!(watch.ago_ms(NOW), None);
    watch.observe(70.3, NOW - 42_000);
    watch.observe(f32::NAN, NOW - 41_000);
    assert_eq!(watch.last, Some(LastReading { value: 70.3, at_ms: NOW - 42_000 }));
    assert_eq!(watch.ago_ms(NOW), Some(42_000));
    // A clock that went backwards does not go negative.
    assert_eq!(watch.ago_ms(NOW - 50_000), Some(0));
}

#[test]
fn the_lost_sensor_banner_names_it_says_when_and_offers_the_first_profile_it_drives() {
    let config = Config::example();
    let mut block = example_block(NOW);
    block.gpu_core = f32::NAN;
    let view = EngineView::Running;
    let watch = watching(None, Some((70.3, NOW - 42_000)));
    let bar = banner(&live(&config, Some(&block), &view, &watch), &[BuiltIn::Gpu]).unwrap();
    assert_eq!(bar.severity, Severity::Warning);
    assert_eq!(bar.title, "GPU core stopped reporting 42 s ago");
    assert_eq!(
        bar.message,
        "Affected profiles hold the last reading for up to 3 seconds, then request full duty. See the applied duty and RPM below."
    );
    let action = bar.action.unwrap();
    assert_eq!(action.label, "Show the Case profile");
    assert_eq!(action.what, BannerAction::ShowProfile(2));
    assert_eq!(action.what.kind(), ActionKind::Secondary);
    // Never seen in this window: no "when".
    let bar = banner(&live(&config, Some(&block), &view, &NO_WATCH), &[BuiltIn::Gpu]).unwrap();
    assert_eq!(bar.title, "GPU core is not reporting");
    // Both lost: the most recent loss is named.
    block.cpu_package = f32::NAN;
    let watch = watching(Some((57.7, NOW - 10_000)), Some((70.3, NOW - 42_000)));
    let bar = banner(&live(&config, Some(&block), &view, &watch), &[BuiltIn::Cpu, BuiltIn::Gpu]).unwrap();
    assert_eq!(bar.title, "CPU package and GPU core stopped reporting 10 s ago");
    assert!(bar.message.contains("request full duty"));
}

#[test]
fn a_lost_sensor_outranks_a_refused_config() {
    let config = Config::example();
    let mut block = example_block(NOW);
    block.gpu_core = f32::NAN;
    let view = EngineView::ConfigError("line 3: expected a number".into());
    let watch = watching(None, Some((70.3, NOW - 42_000)));
    let bar = banner(&live(&config, Some(&block), &view, &watch), &[BuiltIn::Gpu]).unwrap();
    assert_eq!(bar.title, "GPU core stopped reporting 42 s ago");
}

// ---- the overview model -----------------------------------------------------------------------

#[test]
fn the_fan_card_marks_a_saved_configuration_the_live_engine_has_not_acknowledged() {
    let config = Config::example();
    let block = example_block(NOW);
    let mut hist = Histories::new();
    let paused = EngineView::Paused(String::new());
    let refused = EngineView::ConfigError(String::new());
    let failed = EngineView::Failed(String::new());
    for (view, unconfirmed, pending) in [
        (&EngineView::Running, false, false),
        (&EngineView::Running, true, true),
        (&paused, true, true),
        (&EngineView::Starting, true, true),
        // A refused file has its own banner; a stopped or failed engine runs no configuration.
        (&refused, true, false),
        (&failed, true, false),
        (&EngineView::Off, true, false),
    ] {
        let live = Live { unconfirmed, ..live(&config, Some(&block), view, &NO_WATCH) };
        assert_eq!(overview(&live, &mut hist).pending, pending, "{view:?} unconfirmed {unconfirmed}");
    }
    assert_eq!(fan_card_caption(None, false), "FAN HEADERS");
    assert_eq!(fan_card_caption(None, true), "FAN HEADERS \u{b7} SAVED CONFIG PENDING");
    assert_eq!(fan_card_caption(Some((1, 5)), true), "FAN HEADERS 1\u{2013}5 \u{b7} SAVED CONFIG PENDING");
}

#[test]
fn unused_gpu_is_quiet_and_running_errors_override_the_healthy_badge() {
    let config = Config::generic();
    let mut block = example_block(NOW);
    block.gpu_core = f32::NAN;
    let mut hist = Histories::new();
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &mut hist);
    assert!(model.banner.is_none());
    block.set_message("writing CPU failed");
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &mut hist);
    assert_eq!(model.banner.unwrap().message, "writing CPU failed");
    assert_eq!(model.badge.unwrap().tone, StatusTone::Error);
}

#[test]
fn the_tiles_come_from_the_status_block_and_get_a_history_each() {
    let config = Config::example();
    let block = example_block(NOW);
    let mut hist = Histories::new();
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &mut hist);
    let labels: Vec<&str> = model.tiles.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, ["CPU package", "GPU core", "CPU Avg", "GPU Avg", "Case Temp"]);
    assert_eq!(model.tiles[0].value, Some(57.7));
    assert_eq!(model.tiles[2].value, Some(56.2));
    assert_eq!(model.tiles[2].kind, "Time average \u{b7} 20 s");
    assert_eq!(model.tiles[4].kind, "Mix \u{b7} maximum");
    assert_eq!(model.tiles[2].slot, 2);
    assert_eq!(model.tiles.len(), model.tiles[4].slot + 1);
    assert!(model.tiles.iter().all(|t| t.lost.is_none() && t.failsafe.is_none() && t.hint.is_empty()));
    assert_eq!(model.summary, "5 of 8 on mdfan control");
    assert_eq!(model.poll, "polling every 1 s");
    assert!(model.pause);
    assert_eq!(model.badge.unwrap().label, "Engine running");
    assert!(model.banner.is_none());
}

#[test]
fn a_lost_reading_is_marked_with_its_last_value_and_what_it_touches() {
    let config = Config::example();
    let mut block = example_block(NOW);
    block.gpu_core = f32::NAN;
    let watch = watching(None, Some((70.3, NOW - 42_000)));
    let mut hist = Histories::new();
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &watch), &mut hist);
    let gpu = &model.tiles[1];
    assert_eq!(gpu.value, None);
    assert_eq!(gpu.lost.unwrap().ago_ms, Some(42_000));
    assert_eq!(gpu.lost.unwrap().last.unwrap().value, 70.3);
    assert_eq!(gpu.hint, "");
    // CPU Avg reads only the CPU: untouched. The other two read the GPU.
    assert_eq!(model.tiles[2].failsafe, None);
    assert_eq!(model.tiles[3].failsafe, Some(BuiltIn::Gpu));
    assert_eq!(model.tiles[4].failsafe, Some(BuiltIn::Gpu));
    assert_eq!(model.tiles[3].value, Some(68.7));
    // The fans whose profile reads one of them.
    let failsafe: Vec<bool> = model.rows.iter().map(|r| r.failsafe).collect();
    assert_eq!(failsafe, [false, false, true, true, true, false, false, false]);
    assert_eq!(model.rows[2].chip, "Case \u{b7} failsafe");
    assert_eq!(model.rows[0].chip, "CPU \u{b7} 56.2 \u{b0}C");
    assert_eq!(model.badge.unwrap().label, "Running on failsafe");
    assert_eq!(model.banner.unwrap().title, "GPU core stopped reporting 42 s ago");
    // A loss this window never saw a reading of has no last value and no "when".
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &mut hist);
    let loss = model.tiles[1].lost.unwrap();
    assert_eq!((loss.last, loss.ago_ms), (None, None));
}

/// A raw input the engine reports missing is counted as 100 \u{b0}C only when an assigned profile
/// reads it and it has been missing past the banner's grace. An unused input, or one missing
/// for a moment, shows no reading instead of the failsafe claim.
#[test]
fn an_unused_or_briefly_missing_raw_input_shows_no_reading_not_the_failsafe() {
    let mut block = example_block(NOW);
    block.gpu_core = f32::NAN;
    let mut hist = Histories::new();
    // Briefly missing: the last good reading is within the three-second grace.
    let config = Config::example();
    let watch = watching(None, Some((70.3, NOW - 1_000)));
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &watch), &mut hist);
    let gpu = &model.tiles[1];
    assert_eq!((gpu.value, gpu.lost), (None, None));
    assert_eq!(gpu.hint, "no reading");
    assert!(model.tiles.iter().all(|t| t.failsafe.is_none()));
    // Past the grace it is a loss, counted as 100 \u{b0}C.
    let watch = watching(None, Some((70.3, NOW - 4_000)));
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &watch), &mut hist);
    assert!(model.tiles[1].lost.is_some());
    // Unused: no assigned profile reads the GPU, however long it has been missing.
    let mut config = Config::example();
    for channel in &mut config.channels {
        channel.profile = channel.profile.take().filter(|p| p == "CPU");
    }
    let model = overview(&live(&config, Some(&block), &EngineView::Running, &NO_WATCH), &mut hist);
    let gpu = &model.tiles[1];
    assert_eq!((gpu.value, gpu.lost), (None, None));
    assert_eq!(gpu.hint, "no reading");
    assert!(model.tiles.iter().all(|t| t.failsafe.is_none()));
}

/// A stopped engine's card follows its hand-back record when it can be read: every header it
/// does not list is on BIOS control, and every one it lists is unconfirmed. Without a readable
/// record nothing is claimed.
#[test]
fn a_stopped_engines_card_follows_the_hand_back_record() {
    let config = Config::example();
    let mut hist = Histories::new();
    let card = |hand_back, status| {
        let model = overview(&Live { hand_back, ..live(&config, status, &EngineView::Off, &NO_WATCH) }, &mut Histories::new());
        assert!(model.rows.iter().all(|r| !r.clickable && r.duty == Duty::None && r.speed == Speed::None));
        model
    };
    // Not read yet, or unreadable: as before.
    for hand_back in [None, Some(Err("access denied"))] {
        let model = card(hand_back, None);
        assert_eq!(model.summary, "Header ownership unconfirmed");
        assert_eq!(model.rows[0].chip, "CPU \u{b7} off");
        assert!(model.rows[5..].iter().all(|r| (r.chip.as_str(), r.tone) == ("Unconfirmed", RowTone::Outline)));
    }
    // Every header confirmed back on BIOS control.
    let model = card(Some(Ok(0)), None);
    assert_eq!(model.summary, "all 8 on BIOS control");
    assert!(model.rows.iter().all(|r| (r.chip.as_str(), r.tone) == ("BIOS control", RowTone::Outline)));
    // SYS_FAN2 and SYS_FAN5 recorded: exactly those are unconfirmed.
    let model = card(Some(Ok((1 << 3) | (1 << 6))), None);
    assert_eq!(model.summary, "Check header ownership");
    for (index, row) in model.rows.iter().enumerate() {
        let expected = if index == 3 || index == 6 { ("Unconfirmed", RowTone::Warn) } else { ("BIOS control", RowTone::Outline) };
        assert_eq!((row.chip.as_str(), row.tone), expected, "{}", row.header);
    }
    // A clean stop's message does not change the rule.
    let mut block = running(NOW);
    block.state = EngineState::Stopped as u32;
    block.set_message("Stopped; every fan is on BIOS control");
    assert_eq!(card(None, Some(&block)).summary, "Header ownership unconfirmed");
    let model = card(Some(Ok(0)), Some(&block));
    assert_eq!(model.summary, "all 8 on BIOS control");
    assert!(model.rows.iter().all(|r| r.chip == "BIOS control"));
    // A live engine's own report wins over the record.
    let block = example_block(NOW);
    let running = Live { hand_back: Some(Ok(1 << 6)), ..live(&config, Some(&block), &EngineView::Running, &NO_WATCH) };
    let model = overview(&running, &mut hist);
    assert_eq!(model.rows[6].chip, "BIOS control");
    assert_eq!(model.summary, "5 of 8 on mdfan control");
}

#[test]
fn without_an_engine_nothing_is_lost_and_nothing_drives() {
    let config = Config::example();
    let mut hist = Histories::new();
    let model = overview(&live(&config, None, &EngineView::Off, &NO_WATCH), &mut hist);
    assert_eq!(model.tiles.len(), 5);
    assert!(model.tiles.iter().all(|t| t.value.is_none() && t.lost.is_none() && t.failsafe.is_none()));
    assert_eq!(model.tiles[0].hint, "waiting for the engine");
    assert_eq!(model.tiles[2].kind, "Time average \u{b7} 20 s");
    assert_eq!(model.summary, "Header ownership unconfirmed");
    assert_eq!(model.poll, "");
    assert!(!model.pause);
    assert!(model.badge.is_none());
    assert!(model.banner.is_some());
    assert!(model.rows.iter().all(|r| !r.clickable && r.duty == Duty::None && r.speed == Speed::None));
    // A starting engine is waiting, not broken: its missing GPU reading is no loss.
    let view = EngineView::Starting;
    let model = overview(&live(&config, None, &view, &NO_WATCH), &mut hist);
    assert_eq!(model.tiles[0].hint, "waiting for the first reading");
    assert!(model.tiles[1].lost.is_none());
    assert_eq!(model.badge.unwrap().label, "Starting");
}

#[test]
fn the_histories_follow_the_names_the_engine_reports() {
    let config = Config::example();
    let mut block = example_block(NOW);
    with_sensor(&mut block, 0, "Renamed", 56.2);
    let status = Some(&block);
    let view = EngineView::Running;
    let mut hist = Histories::new();
    let model = overview(&live(&config, status, &view, &NO_WATCH), &mut hist);
    hist.push(model.tiles[2].slot, 56.2);
    assert_eq!(hist.get(model.tiles[2].slot).unwrap().len(), 1);
    // The renamed sensor's history is kept under its new name, and a new reading shows.
    let model = overview(&live(&config, status, &view, &NO_WATCH), &mut hist);
    assert_eq!(model.tiles[2].label, "Renamed");
    assert_eq!(model.tiles[2].samples, 1);
    // A sensor the config does not know has no kind to show.
    assert_eq!(model.tiles[2].kind, "");
    assert!(hist.get(model.tiles[2].slot).is_some());
}

// ---- the fan rows -----------------------------------------------------------------------------

#[test]
fn a_row_says_what_drives_its_fan() {
    let neutral = RowTone::Neutral;
    assert_eq!(fan_chip(None, false, false, f32::NAN), ("BIOS control".to_string(), RowTone::Outline));
    assert_eq!(fan_chip(None, true, false, f32::NAN), ("BIOS control".to_string(), RowTone::Outline));
    assert_eq!(fan_chip(Some("Case"), false, false, 68.7), ("Case \u{b7} off".to_string(), RowTone::Outline));
    assert_eq!(fan_chip(Some("Case"), true, true, 100.0), ("Case \u{b7} failsafe".to_string(), RowTone::Warn));
    assert_eq!(fan_chip(Some("Case"), true, false, 68.7), ("Case \u{b7} 68.7 \u{b0}C".to_string(), neutral));
    assert_eq!(fan_chip(Some("Case"), true, false, f32::NAN), ("Case \u{b7} \u{2014}".to_string(), neutral));
}

#[test]
fn the_rows_come_from_the_config_the_engine_runs_and_its_status() {
    let mut config = Config::example();
    config.channels[4].profile = None; // the Top header goes back to the BIOS
    let mut block = example_block(NOW);
    block.channels[4] = idle();
    let status = Some(&block);
    let rows = fan_rows(&config, status, &EngineView::Running, &[], TEST_BOARD.headers);
    assert_eq!(rows.len(), TEST_BOARD.headers.len());
    let cpu_fan = &rows[0];
    assert_eq!((cpu_fan.name.as_str(), cpu_fan.header.as_str()), ("CPU fan", "CPU_FAN"));
    assert_eq!(cpu_fan.profile.as_deref(), Some("CPU"));
    assert_eq!(cpu_fan.chip, "CPU \u{b7} 56.2 \u{b0}C");
    assert_eq!(cpu_fan.duty, Duty::Engine(26.0));
    assert_eq!(cpu_fan.speed, Speed::Rpm(948));
    assert!(cpu_fan.clickable);
    // The connected front fan is configured without a speed signal.
    assert_eq!(rows[3].speed, Speed::NoTach);
    assert!(rows[3].clickable);
    // Top has no profile any more: the BIOS's, and the engine reads the hardware, so the
    // BIOS's own register and tach show (zeros in this block).
    let spare = &rows[4];
    assert_eq!(spare.chip, "BIOS control");
    assert_eq!(spare.tone, RowTone::Outline);
    assert_eq!((spare.duty, spare.speed, spare.clickable), (Duty::Bios(0.0), Speed::Rpm(0), false));
    assert_eq!(fan_summary(&rows), "4 of 8 on mdfan control");
    // A header the config does not list at all.
    config.channels.retain(|c| c.index != 7);
    let rows = fan_rows(&config, status, &EngineView::Running, &[], TEST_BOARD.headers);
    assert_eq!(rows[7].name, "Channel 7");
    assert_eq!(rows[7].chip, "BIOS control");
}

/// A saved config that releases a header does not reach the engine at once: while the engine
/// still drives the header, the row says the release is pending beside the engine's duty rather
/// than claiming the BIOS has it. Once the engine lets go, the row reads BIOS control.
#[test]
fn a_saved_release_is_pending_while_the_engine_still_drives_the_header() {
    let mut config = Config::example();
    config.channels[4].profile = None;
    let mut block = example_block(NOW);
    let rows = fan_rows(&config, Some(&block), &EngineView::Running, &[], TEST_BOARD.headers);
    let top = &rows[4];
    assert_eq!((top.chip.as_str(), top.tone), (RELEASE_PENDING, RowTone::Neutral));
    assert_eq!(top.chip, "BIOS \u{b7} pending");
    assert_eq!(top.duty, Duty::Engine(44.0));
    // There is no profile left to open, but the engine still counts as driving it.
    assert!(!top.clickable && !top.failsafe);
    assert_eq!(fan_summary(&rows), "5 of 8 on mdfan control");
    // The engine has applied the change and handed the header back.
    block.channels[4] = chan(0, 90, 0, 0, f32::NAN, f32::NAN);
    let rows = fan_rows(&config, Some(&block), &EngineView::Running, &[], TEST_BOARD.headers);
    assert_eq!((rows[4].chip.as_str(), rows[4].tone), ("BIOS control", RowTone::Outline));
    assert_eq!(rows[4].duty, Duty::Bios(90.0 * 100.0 / 255.0));
    assert_eq!(fan_summary(&rows), "4 of 8 on mdfan control");
}

#[test]
fn with_no_engine_the_rows_say_their_profile_is_off() {
    let config = Config::example();
    let mut block = example_block(NOW);
    // Off: no engine at all. Failed: one that cannot read the hardware, whose block describes no
    // header (as the engine publishes it). Both leave the cells empty rather than show readings
    // nobody took.
    block.set_board(TEST_BOARD.name, 0);
    for view in [EngineView::Off, EngineView::Failed(String::new())] {
        let rows = fan_rows(&config, Some(&block), &view, &[], TEST_BOARD.headers);
        assert_eq!(rows[0].chip, "CPU \u{b7} off");
        assert_eq!(rows[0].tone, RowTone::Outline);
        assert_eq!((rows[0].duty, rows[0].speed), (Duty::None, Speed::None));
        assert!(!rows[0].clickable);
        assert_eq!(fan_summary(&rows), "Header ownership unconfirmed");
    }
}

/// A Failed engine that still reads the board (configuration unavailable, recovery needed)
/// publishes each header's mode: a header read on BIOS control says so, and only an unconfirmed
/// (2) or manual (1) header is flagged.
#[test]
fn a_failed_engine_that_reads_the_board_shows_each_headers_published_mode() {
    let config = Config::example();
    let mut block = example_block(NOW);
    for channel in &mut block.channels {
        channel.manual = 0;
        channel.applied_duty = f32::NAN;
    }
    block.state = EngineState::Failed as u32;
    block.set_message("Configuration unavailable. mdfan controls no fan; every header reads BIOS control.");
    let view = EngineView::Failed(block.message().to_string());
    let rows = fan_rows(&config, Some(&block), &view, &[], TEST_BOARD.headers);
    assert_eq!(rows[0].chip, "CPU \u{b7} off");
    assert_eq!(rows[0].duty, Duty::Bios(f32::from(block.channels[0].pwm_raw) * 100.0 / 255.0));
    for row in &rows[5..] {
        assert_eq!(row.chip, "BIOS control");
        assert_eq!(row.tone, RowTone::Outline);
    }
    assert_eq!(fan_summary(&rows), "all 8 on BIOS control");

    block.channels[6].manual = 2;
    block.channels[7].manual = 1;
    let rows = fan_rows(&config, Some(&block), &view, &[], TEST_BOARD.headers);
    assert_eq!(rows[5].chip, "BIOS control");
    assert_eq!((rows[6].chip.as_str(), rows[6].tone), ("Unconfirmed", RowTone::Warn));
    assert_eq!((rows[7].chip.as_str(), rows[7].tone), ("Manual", RowTone::Warn));
    assert_eq!(fan_summary(&rows), "Header ownership unconfirmed");

    // Stale telemetry is an engine off: nothing is claimed.
    let rows = fan_rows(&config, Some(&block), &EngineView::Off, &[], TEST_BOARD.headers);
    assert!(rows[5..].iter().all(|row| row.chip == "Unconfirmed"));
}

/// While the engine is paused (or alive with a header it does not drive), the row shows the
/// BIOS's own PWM register as the duty and the live tach: the fans spin under the BIOS, so an
/// em dash would read as a stopped fan. A stale or absent block stays empty.
#[test]
fn a_paused_engine_shows_the_bios_duty_and_the_live_tach() {
    let config = Config::example();
    let mut block = example_block(NOW);
    for channel in &mut block.channels { channel.manual = 0; }
    block.state = EngineState::Paused as u32;
    block.set_message("Paused: every fan is on BIOS control until you resume");
    let view = EngineView::Paused(block.message().to_string());
    let status = Some(&block);
    let rows = fan_rows(&config, status, &view, &[], TEST_BOARD.headers);
    // The CPU fan's profile is still on the channel, but the BIOS has the header: "off", not
    // clickable, and the BIOS's own register where the applied duty was.
    assert_eq!(rows[0].chip, "CPU \u{b7} off");
    assert!(!rows[0].clickable);
    let register = f32::from(block.channels[0].pwm_raw);
    assert_eq!(rows[0].duty, Duty::Bios(register * 100.0 / 255.0));
    assert_eq!(rows[0].speed, Speed::Rpm(948));
    // A valid zero remains visible even on a BIOS-controlled header.
    assert_eq!(rows[5].chip, "BIOS control");
    assert_eq!(rows[5].duty, Duty::Bios(0.0));
    assert_eq!(rows[5].speed, Speed::Rpm(0));
    assert_eq!(fan_summary(&rows), "all 8 on BIOS control");
    block.channels[0].manual = 1;
    block.channels[0].rpm_valid = 0;
    let uncertain = fan_rows(&config, Some(&block), &view, &[], TEST_BOARD.headers);
    assert_eq!(uncertain[0].chip, "Manual");
    assert_eq!((uncertain[0].duty, uncertain[0].speed), (Duty::None, Speed::None));
    assert_eq!(fan_summary(&uncertain), "Header ownership unconfirmed");
    // A stale block is an engine off: the cells go empty again.
    let mut stale = block;
    stale.unix_ms = NOW - STALE_MS - 1;
    let rows = fan_rows(&config, Some(&stale), &EngineView::Off, &[], TEST_BOARD.headers);
    assert_eq!((rows[0].duty, rows[0].speed), (Duty::None, Speed::None));
}

// ---- the histories ----------------------------------------------------------------------------

#[test]
fn a_history_keeps_the_last_readings_and_measures_the_drift() {
    let mut history = History::new(4);
    assert_eq!(history.span(), None);
    assert_eq!(history.drift(2), None);
    assert_eq!(history.last(), None);
    for value in [50.0, 51.0, f32::NAN, 53.0, 54.0] {
        history.push(value);
    }
    assert_eq!(history.len(), 4);
    assert_eq!(history.last(), Some(54.0));
    assert_eq!(history.ago(0), Some(54.0));
    assert!(history.ago(2).unwrap().is_nan());
    assert_eq!(history.ago(3), Some(51.0));
    assert_eq!(history.ago(4), None);
    assert_eq!(history.drift(1), Some(1.0));
    assert_eq!(history.drift(2), None); // across the gap
    assert_eq!(history.drift(9), None);
    // 51..54 padded by a degree (15 % would be less than the least padding).
    assert_eq!(history.span(), Some((50.0, 55.0)));
}

#[test]
fn a_flat_history_is_not_a_cliff() {
    let mut history = History::new(8);
    for _ in 0..8 {
        history.push(60.0);
    }
    assert_eq!(history.span(), Some((59.0, 61.0)));
    assert_eq!(history.drift(7), Some(0.0));
}

#[test]
fn one_slot_per_name_made_on_first_use_and_dropped_when_no_longer_shown() {
    let mut hist = Histories::new();
    assert_eq!(hist.slot("cpu_package"), 0);
    assert_eq!(hist.slot("gpu_core"), 1);
    assert_eq!(hist.slot("cpu_package"), 0);
    hist.push(0, 57.7);
    hist.push(9, 1.0); // no such slot: nothing happens
    assert_eq!(hist.get(0).unwrap().last(), Some(57.7));
    assert_eq!(hist.get(2), None);
    hist.retain(&["gpu_core"]);
    // Only the gpu_core slot is left, and it is the first one now.
    assert_eq!(hist.get(1), None);
    assert_eq!(hist.get(0).unwrap().len(), 0);
    assert_eq!(hist.slot("gpu_core"), 0);
    assert_eq!(Histories::new().slot("cpu_package"), 0);
}

// ---- the sensors page -------------------------------------------------------------------------

#[test]
fn a_kind_is_written_in_plain_words() {
    let text = |kind| sensor_kind_text(&kind);
    assert_eq!(text(SensorKind::TimeAverage { source: "x".into(), time_window_seconds: 20 }), "Time average \u{b7} 20 s");
    assert_eq!(
        text(SensorKind::ExponentialMovingAvg { source: "x".into(), time_window_seconds: 10 }),
        "EMA \u{b7} 10 s"
    );
    assert_eq!(
        text(SensorKind::Mix { mix_function: MixFunction::Max, sources: vec![] }),
        "Mix \u{b7} maximum"
    );
    assert_eq!(mix_function_text(MixFunction::Min), "minimum");
    assert_eq!(mix_function_text(MixFunction::Avg), "average");
    assert_eq!(mix_function_text(MixFunction::Delta), "delta");
    assert_eq!(mix_function_text(MixFunction::Sum), "sum");
}

#[test]
fn the_fans_of_a_profile_come_in_header_order() {
    let config = Config::example();
    assert_eq!(fans_of(&config, "Case"), vec!["Rear", "Front", "Top"]);
    assert_eq!(fans_of(&config, "Pump"), vec!["Pump"]);
    assert!(fans_of(&config, "Nope").is_empty());
}

#[test]
fn a_sensor_note_says_what_the_sensor_is_for() {
    let config = Config::example();
    assert_eq!(sensor_note(&config, 9), None);
    let note = sensor_note(&config, 0).unwrap();
    assert!(
        note.starts_with("CPU Avg drives the CPU and Pump profiles, which run CPU fan and Pump."),
        "{note}"
    );
    assert!(note.contains("A time average trails its input"), "{note}");
    let note = sensor_note(&config, 2).unwrap();
    assert!(
        note.starts_with("Case Temp drives the Case profile, which runs Rear, Front, and Top."),
        "{note}"
    );
    assert!(note.ends_with("It follows the warmest of its inputs."), "{note}");
    let mut config = Config::example();
    config.profiles.clear();
    let note = sensor_note(&config, 2).unwrap();
    assert!(note.starts_with("Case Temp drives no profile yet. "), "{note}");
}

/// Renaming a sensor rewrites what reads it by name: the profiles that use it as their input
/// and the mixes that take it as a source. A same-name rename and an index past the end do
/// nothing.
#[test]
fn renaming_a_sensor_rewrites_the_profiles_and_mixes_that_read_it() {
    let mut config = Config::example();
    // 0 CPU Avg (reads cpu_package); 2 Case Temp mixes CPU Avg and GPU Avg; the CPU and Pump
    // profiles read CPU Avg.
    for kind in [
        SensorKind::TimeAverage { source: "CPU Avg".into(), time_window_seconds: 5 },
        SensorKind::ExponentialMovingAvg { source: "CPU Avg".into(), time_window_seconds: 5 },
    ] {
        config.sensors.push(fanctl_core::config::CustomSensor { name: format!("Window {}", config.sensors.len()), kind });
    }
    rename_sensor(&mut config, 0, "CPU Smoothed");
    assert!(config.validate().is_ok());
    assert_eq!(config.sensors.last().unwrap().kind.sources(), ["CPU Smoothed"]);
    assert_eq!(config.sensors[0].name, "CPU Smoothed");
    assert_eq!(config.profiles[0].sensor, "CPU Smoothed");
    assert_eq!(config.profiles[1].sensor, "CPU Smoothed");
    assert_eq!(config.profiles[2].sensor, "Case Temp");
    let sources = match &config.sensors[2].kind {
        SensorKind::Mix { sources, .. } => sources,
        _ => panic!("Case Temp is a mix"),
    };
    assert_eq!(sources, &vec!["CPU Smoothed".to_string(), "GPU Avg".to_string()]);
    assert_eq!(config.sensors[2].name, "Case Temp", "the others keep their names");
    // Nothing to do, done.
    let before = config.clone();
    rename_sensor(&mut config, 0, "CPU Smoothed");
    rename_sensor(&mut config, 9, "Ghost");
    assert_eq!(config, before);
}

// ---- the fans page ----------------------------------------------------------------------------

#[test]
fn the_identify_button_counts_down_then_waits_then_rests() {
    assert_eq!(identify_longest(), "Identifying \u{b7} 5 s");
    assert_eq!(identify_label(4, true), "Identifying \u{b7} 4 s");
    assert_eq!(identify_label(0, true), "Identifying\u{2026}");
    assert_eq!(identify_label(0, false), "Identify");
}

#[test]
fn speed_signal_comes_from_the_header_and_fan_setting() {
    let config = Config::example();
    let mut block = example_block(NOW);
    block.channels[3].rpm = 1200;
    block.channels[4].rpm = 0;
    let rows = fan_rows(&config, Some(&block), &EngineView::Running, &[], TEST_BOARD.headers);
    assert_eq!(rows[3].speed, Speed::NoTach, "Front is configured without a speed signal");
    assert_eq!(rows[4].speed, Speed::Rpm(0), "a valid zero is distinct from a missing reading");
    block.channels[4].rpm_valid = 0;
    let missing = fan_rows(&config, Some(&block), &EngineView::Running, &[], TEST_BOARD.headers);
    assert_eq!(missing[4].speed, Speed::None);
    let header = Header { has_tach: false, ..TEST_BOARD.headers[0] };
    assert_eq!(fan_speed(&header, Some(&config.channels[0]), Some(1200)), Speed::NoTach);
    assert!(fans_note().contains("Check No tach if the connected fan has no speed signal."));
}

#[test]
fn changing_only_tach_marks_the_fans_page_as_edited() {
    let saved = Config::example();
    let mut edit = saved.clone();
    edit.channels[2].tach = false;
    let changes = pending(&saved, &edit);
    assert_eq!(changes.total(), 1);
    assert_eq!(changes.footer(Page::Fans).as_deref(), Some("1 unsaved change to Rear"));
    assert!(apply_enabled(&changes));
    edit.channels[2].tach = true;
    assert!(pending(&saved, &edit).is_empty());
}

// ---- the footer and the rail's badges ---------------------------------------------------------

fn pending_of(edit: &Config) -> Pending {
    pending(&Config::example(), edit)
}

#[test]
fn nothing_pending_is_nothing() {
    let changes = pending_of(&Config::example());
    assert!(changes.is_empty());
    assert_eq!(changes.total(), 0);
    assert_eq!(changes.footer(Page::Curves), None);
    for page in Page::ALL {
        assert_eq!(changes.count_on(page), None);
    }
    assert!(!apply_enabled(&changes));
}

#[test]
fn two_changes_to_a_profile_count_two_and_name_its_fans() {
    let mut edit = Config::example();
    edit.profiles[2].speed_profile[3] = (78.0, 60);
    if let FunctionKind::Standard { deviance, .. } = &mut edit.profiles[2].function.kind {
        *deviance = Some(2.5);
    }
    let changes = pending_of(&edit);
    assert_eq!(changes.total(), 2);
    assert_eq!(changes.edits.len(), 1);
    assert!(apply_enabled(&changes));
    assert_eq!(changes.count_on(Page::Curves), Some(2));
    assert_eq!(changes.count_on(Page::Fans), None);
    assert_eq!(
        changes.footer(Page::Curves).as_deref(),
        Some("2 unsaved changes to Case \u{b7} Apply changes all 3 of its fans")
    );
    // Seen from another page, the footer says where the edits are.
    assert_eq!(
        changes.footer(Page::Sensors).as_deref(),
        Some("2 unsaved changes to Case, on Curves \u{b7} Apply changes all 3 of its fans")
    );
    assert_eq!(
        changes.footer(Page::Overview).as_deref(),
        Some("2 unsaved changes to Case, on Curves \u{b7} Apply changes all 3 of its fans")
    );
}
#[test]
fn one_change_is_one_and_a_profile_with_a_single_fan_says_so() {
    let mut edit = Config::example();
    edit.profiles[1].sensor = "cpu_package".into();
    let changes = pending_of(&edit);
    assert_eq!(
        changes.footer(Page::Curves).as_deref(),
        Some("1 unsaved change to Pump \u{b7} Apply changes its fan")
    );
    // A profile nothing is driven by has nothing to warn about; with other pages changed too,
    // the footer sums per page.
    edit.profiles[0].sensor = "gpu_core".into();
    edit.channels[0].profile = None;
    let changes = pending_of(&edit);
    assert_eq!(
        changes.footer(Page::Curves).as_deref(),
        Some("3 unsaved changes \u{b7} 2 on Curves, 1 on Fans")
    );
}

#[test]
fn every_setting_of_a_profile_counts() {
    let mut edit = Config::example();
    let profile = &mut edit.profiles[0];
    profile.sensor = "gpu_core".into(); // 1
    profile.speed_profile[0].1 += 1; // 1
    let function = &mut profile.function;
    function.step_size_min += 1; // 1
    function.step_size_max += 1; // 1
    function.step_size_min_decreasing += 1; // 1
    function.step_size_max_decreasing += 1; // 1
    function.threshold_hopping = false; // 1
    function.bypass_min_at_extremes = true; // 1
    if let FunctionKind::Standard {
        deviance,
        only_downward,
        response_delay,
        deviance_decreasing,
        response_delay_decreasing,
        ignore_hysteresis_at_limits: _,
    } = &mut function.kind
    {
        *deviance = Some(3.0); // 1
        *only_downward = Some(true); // 1
        *response_delay = Some(5); // 1
        *deviance_decreasing = None; // 1
        *response_delay_decreasing = None; // 1
    }
    assert_eq!(pending_of(&edit).total(), 13);
}

#[test]
fn a_config_written_out_in_full_counts_its_extra_words_as_changes() {
    // The example config with every down value spelled out is not the same file as one that
    // leaves them out, so the window does not call it "nothing pending".
    let text = Config::example().to_toml();
    let plain: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("deviance_decreasing") && !line.starts_with("response_delay_decreasing"))
        .collect();
    let sparse = Config::from_toml(&plain.join("\n")).unwrap();
    let changes = pending(&Config::example(), &sparse);
    // Both down values of each of the three profiles.
    assert_eq!(changes.total(), 6);
    assert_eq!(changes.count_on(Page::Curves), Some(6));
}

#[test]
fn a_sensor_and_a_fan_are_counted_on_their_own_pages() {
    let mut edit = Config::example();
    // A rename plus a change to the renamed sensor: matched by name, the rename is a removal
    // and an addition of the new name.
    edit.sensors[0].name = "CPU Smoothed".into();
    if let SensorKind::TimeAverage { time_window_seconds, .. } = &mut edit.sensors[0].kind {
        *time_window_seconds = 30;
    }
    let changes = pending_of(&edit);
    assert_eq!(changes.count_on(Page::Sensors), Some(2));
    assert!(changes.edits.iter().any(|e| e.phrase == "(the new sensor CPU Smoothed)"), "{:?}", changes.edits);
    assert!(changes.edits.iter().any(|e| e.phrase == "(sensor CPU Avg removed)"), "{:?}", changes.edits);
    let mut edit = Config::example();
    edit.channels[2].min_duty = 35;
    let changes = pending_of(&edit);
    assert_eq!(changes.footer(Page::Fans).as_deref(), Some("1 unsaved change to Rear"));
    assert_eq!(changes.count_on(Page::Fans), Some(1));
}

#[test]
fn changes_on_several_pages_are_summed_per_page() {
    let mut edit = Config::example();
    edit.profiles[2].speed_profile[3] = (78.0, 60);
    if let FunctionKind::Standard { deviance, .. } = &mut edit.profiles[2].function.kind {
        *deviance = Some(2.5);
    }
    edit.channels[2].min_duty = 35;
    edit.channels[3].name = "Floor".into();
    let changes = pending_of(&edit);
    assert_eq!(changes.total(), 4);
    assert_eq!(
        changes.footer(Page::Fans).as_deref(),
        Some("4 unsaved changes \u{b7} 2 on Curves, 2 on Fans")
    );
    assert_eq!(changes.count_on(Page::Curves), Some(2));
    assert_eq!(changes.count_on(Page::Fans), Some(2));
    assert_eq!(changes.count_on(Page::Sensors), None);
}

#[test]
fn an_added_or_removed_sensor_counts_once() {
    let mut edit = Config::example();
    edit.sensors.push(CustomSensor {
        name: "GPU EMA".into(),
        kind: SensorKind::ExponentialMovingAvg { source: SOURCE_GPU_CORE.into(), time_window_seconds: 8 },
    });
    let changes = pending_of(&edit);
    assert_eq!(changes.footer(Page::Sensors).as_deref(), Some("1 unsaved change (the new sensor GPU EMA)"));
    assert_eq!(changes.count_on(Page::Sensors), Some(1));
    // Removed: named as removed, in the list of what else that change touched.
    let mut removed = Config::example();
    removed.sensors.pop();
    removed.profiles.retain(|p| p.sensor != "Case Temp");
    for channel in &mut removed.channels {
        if channel.profile.as_deref() == Some("Case") {
            channel.profile = None;
        }
    }
    let changes = pending(&Config::example(), &removed);
    assert!(changes.edits.iter().any(|e| e.phrase == "(sensor Case Temp removed)"));
    assert!(changes.edits.iter().any(|e| e.phrase == "(profile Case removed)"));
    assert_eq!(changes.count_on(Page::Sensors), Some(1));
    assert_eq!(changes.count_on(Page::Curves), Some(1));
    assert_eq!(changes.count_on(Page::Fans), Some(3));
}

/// Removing a sensor in the middle reports the removal only: the sensors after it keep their
/// names, so matching by name does not turn them into phantom edits.
#[test]
fn removing_a_mid_list_sensor_reports_the_removal_only() {
    let mut edit = Config::example();
    edit.sensors.remove(1); // GPU Avg, the middle of the three
    let changes = pending(&Config::example(), &edit);
    assert_eq!(changes.count_on(Page::Sensors), Some(1), "{:?}", changes.edits);
    assert_eq!(
        changes.footer(Page::Sensors).as_deref(),
        Some("1 unsaved change (sensor GPU Avg removed)")
    );
}

#[test]
fn acceptance_needs_the_selected_name_not_just_identical_settings() {
    let revision = Config::example().revision();
    let published = named_revision(revision, "Default");
    assert!(engine_accepted(published, revision, "Default"));
    assert!(engine_accepted(published, revision, "default"));
    // A switch to "Night" with the same settings is not accepted until the engine loads it.
    assert!(!engine_accepted(published, revision, "Night"));
    assert!(engine_accepted(named_revision(revision, "Night"), revision, "Night"));
    // Other settings under the same name.
    assert!(!engine_accepted(published, Config::generic().revision(), "Default"));
    // Nothing known on either side.
    assert!(!engine_accepted(0, revision, "Default"));
    assert!(!engine_accepted(0, 0, "Default"));
}

#[test]
fn an_engine_that_publishes_settings_alone_is_accepted_as_before() {
    let revision = Config::example().revision();
    assert!(engine_accepted(revision, revision, "Default"));
    assert!(engine_accepted(revision, revision, "Night"));
    assert!(!engine_accepted(Config::generic().revision(), revision, "Default"));
}

#[test]
fn the_quiet_footer_line_tells_the_truth_about_the_engine() {
    assert_eq!(
        footer_quiet(&EngineView::Running, false, true),
        "All changes applied \u{b7} the engine is using this config"
    );
    assert_eq!(
        footer_quiet(&EngineView::ConfigError(String::new()), false, false),
        "Saved on disk · the engine refused a configuration"
    );
    assert_eq!(
        footer_quiet(&EngineView::Paused(String::new()), false, true),
        "All changes applied \u{b7} the engine is paused"
    );
    assert_eq!(
        footer_quiet(&EngineView::Running, true, false),
        "No config file yet \u{b7} these are the built-in defaults \u{b7} Apply saves them"
    );
}

#[test]
fn the_quiet_footer_says_applied_only_with_the_engines_acknowledgement() {
    let waiting = "Saved on disk \u{b7} waiting for engine confirmation";
    let paused = EngineView::Paused(String::new());
    assert_eq!(footer_quiet(&EngineView::Running, false, false), waiting);
    assert_eq!(footer_quiet(&paused, false, false), waiting);
    assert_eq!(footer_quiet(&EngineView::Starting, false, false), waiting);
    assert_eq!(footer_quiet(&EngineView::Starting, false, true), "All changes applied \u{b7} the engine is starting");
    // Neither a stopped nor a failed engine acknowledges anything now, whatever it last published.
    for accepted in [false, true] {
        assert_eq!(footer_quiet(&EngineView::Off, false, accepted), "Saved on disk \u{b7} the engine is not running");
        assert_eq!(
            footer_quiet(&EngineView::Failed(String::new()), false, accepted),
            "Saved on disk \u{b7} the engine is not controlling the fans"
        );
    }
}

// ---- the response settings --------------------------------------------------------------------

#[test]
fn a_down_value_left_out_is_the_up_one() {
    let mut function = standard(None, None);
    let resp = response(&function).unwrap();
    assert_eq!((resp.deviance_up, resp.deviance_down), (2.0, 2.0));
    assert_eq!((resp.delay_up, resp.delay_down), (3, 3));
    assert_eq!((resp.step_up, resp.step_down), (4, 2));
    assert_eq!((resp.skip_up, resp.skip_down), (1, None));
    // Set apart: those.
    function = standard(Some(4.0), Some(8));
    let resp = response(&function).unwrap();
    assert_eq!((resp.deviance_down, resp.delay_down), (4.0, 8));
    // Left out entirely: the engine's own defaults.
    function.kind = FunctionKind::Standard {
        deviance: None,
        only_downward: None,
        response_delay: None,
        deviance_decreasing: None,
        response_delay_decreasing: None,
        ignore_hysteresis_at_limits: None,
    };
    let resp = response(&function).unwrap();
    assert_eq!((resp.deviance_up, resp.delay_up), (DEVIANCE_DEFAULT, DELAY_DEFAULT));
}

#[test]
fn the_step_sizes_are_the_engines() {
    let mut function = standard(None, None);
    assert_eq!(step_sizes(&function), (1, 4, 1, 2));
    // A least-down of 0: the down sizes are the up ones, whatever the rest says.
    function.step_size_min_decreasing = 0;
    function.step_size_max_decreasing = 9;
    assert_eq!(step_sizes(&function), (1, 4, 1, 4));
    // A most of 0: a fixed step of the least.
    function.step_size_min_decreasing = 2;
    function.step_size_max_decreasing = 0;
    assert_eq!(step_sizes(&function), (1, 4, 2, 2));
    function.step_size_max = 0;
    assert_eq!(step_sizes(&function), (1, 1, 2, 2));
}

#[test]
fn editing_a_down_value_sets_it_and_the_up_one_stays() {
    let mut function = standard(None, None);
    set_deviance_down(&mut function, 4.0);
    set_delay_down(&mut function, 8);
    let resp = response(&function).unwrap();
    assert_eq!((resp.deviance_up, resp.deviance_down), (2.0, 4.0));
    assert_eq!((resp.delay_up, resp.delay_down), (3, 8));
    set_deviance_up(&mut function, 3.0);
    set_delay_up(&mut function, 5);
    let resp = response(&function).unwrap();
    assert_eq!((resp.deviance_up, resp.deviance_down), (3.0, 4.0));
    assert_eq!((resp.delay_up, resp.delay_down), (5, 8));
}

#[test]
fn a_down_step_of_its_own_makes_the_down_sizes_its_own() {
    let mut function = standard(None, None);
    function.step_size_min_decreasing = 0;
    function.step_size_max_decreasing = 0;
    set_step_down(&mut function, 1);
    let resp = response(&function).unwrap();
    assert_eq!((resp.step_up, resp.step_down, resp.skip_down), (4, 1, None));
    // The least-down it stood for is kept, so nothing else changes.
    assert_eq!(function.step_size_min_decreasing, function.step_size_min);
    set_step_up(&mut function, 10);
    assert_eq!(response(&function).unwrap().step_up, 10);
}

#[test]
fn a_shared_smallest_change_stays_shared_and_a_set_one_keeps_its_value() {
    let mut function = standard(None, None);
    set_skip_up(&mut function, 3);
    assert_eq!((function.step_size_min, function.step_size_min_decreasing), (3, 3));
    assert_eq!(response(&function).unwrap().skip_down, None);
    set_skip_down(&mut function, 2);
    assert_eq!(response(&function).unwrap().skip_down, Some(2));
    set_skip_up(&mut function, 4);
    assert_eq!((function.step_size_min, function.step_size_min_decreasing), (4, 2));
    // A least-down of 0 means "the up one": it keeps meaning that.
    function.step_size_min_decreasing = 0;
    set_skip_up(&mut function, 5);
    assert_eq!((function.step_size_min, function.step_size_min_decreasing), (5, 0));
    // Never zero: the validation refuses it.
    set_skip_up(&mut function, 0);
    assert_eq!(function.step_size_min, 1);
}

#[test]
fn every_field_keeps_the_smallest_change_within_the_steps() {
    let mut function = standard(None, None);
    for (min_down, max, max_down) in [(0u8, 0u8, 0u8), (2, 3, 5), (5, 100, 7), (1, 1, 1)] {
        function.step_size_min_decreasing = min_down;
        function.step_size_max = max;
        function.step_size_max_decreasing = max_down;
        for (least, greatest, value, decimals) in response_fields(&response(&function).unwrap()) {
            assert!(
                least <= value && value <= greatest,
                "{least} <= {value} <= {greatest} for {min_down}/{max}/{max_down}"
            );
            assert!(decimals <= 1);
        }
    }
}

#[test]
fn setting_a_down_value_on_a_config_that_leaves_it_out_is_one_change() {
    // The same profile without its down values: the window shows the up ones in their place.
    let mut saved = Config::example();
    for profile in &mut saved.profiles {
        if let FunctionKind::Standard { deviance_decreasing, response_delay_decreasing, .. } = &mut profile.function.kind {
            *deviance_decreasing = None;
            *response_delay_decreasing = None;
        }
    }
    let mut edit = saved.clone();
    assert!(pending(&saved, &edit).is_empty());
    set_deviance_down(&mut edit.profiles[0].function, 4.0);
    let changes = pending(&saved, &edit);
    assert_eq!(changes.total(), 1);
    assert_eq!(
        changes.footer(Page::Curves).as_deref(),
        Some("1 unsaved change to CPU \u{b7} Apply changes its fan")
    );
}

#[test]
fn a_profile_without_a_response_gets_one_when_a_value_is_set() {
    let mut function = Function::default();
    assert_eq!(function.kind, FunctionKind::Identity);
    assert!(response(&function).is_none());
    set_delay_up(&mut function, 6);
    let FunctionKind::Standard {
        deviance,
        only_downward,
        response_delay,
        deviance_decreasing,
        response_delay_decreasing,
        ..
    } = function.kind
    else {
        panic!("the function is Standard now");
    };
    assert_eq!((deviance, only_downward, response_delay), (Some(2.0), Some(false), Some(6)));
    assert!(deviance_decreasing.is_none() && response_delay_decreasing.is_none());
    set_response_kind(&mut function, 0, false, &mut ResponseMemory::default());
    assert_eq!(function.kind, FunctionKind::Identity);
    // An incomplete Standard function is completed by the first edit: the engine ignores one
    // that lacks a field.
    function.kind = FunctionKind::Standard {
        deviance: Some(3.0),
        only_downward: None,
        response_delay: Some(4),
        deviance_decreasing: None,
        response_delay_decreasing: None,
        ignore_hysteresis_at_limits: None,
    };
    set_step_down(&mut function, 2);
    let FunctionKind::Standard { deviance, only_downward, response_delay, .. } = function.kind else {
        panic!("still Standard");
    };
    assert_eq!((deviance, only_downward, response_delay), (Some(3.0), Some(false), Some(4)));
}

/// Switching a profile to Direct and back keeps its values: the Standard fields wait in the
/// session's memory instead of being lost to the defaults. A profile that had no Standard
/// response still gets the completed default, and the profiles do not bleed into each other.
#[test]
fn switching_to_direct_and_back_keeps_the_standard_values() {
    let mut memory = ResponseMemory::default();
    let mut function = standard(None, None); // deviance 2.0, delay 3
    set_deviance_up(&mut function, 2.5);
    set_delay_up(&mut function, 7);
    function.step_size_max = 4;
    set_response_kind(&mut function, 0, false, &mut memory);
    assert_eq!(function.kind, FunctionKind::Identity);
    assert_eq!((function.step_size_min, function.step_size_max), (1, 100));
    set_response_kind(&mut function, 0, true, &mut memory);
    assert_eq!(function.step_size_max, 4);
    let FunctionKind::Standard { deviance, response_delay, .. } = &function.kind else {
        panic!("Standard again");
    };
    assert_eq!((*deviance, *response_delay), (Some(2.5), Some(7)), "the round trip kept the values");
    // A profile that was Identity gets the defaults, as before.
    let mut fresh = Function::default();
    set_response_kind(&mut fresh, 1, false, &mut memory);
    set_response_kind(&mut fresh, 1, true, &mut memory);
    assert_eq!(response(&fresh).unwrap().deviance_up, DEVIANCE_DEFAULT);
    // And profile 0 switches once more and keeps its own again.
    set_response_kind(&mut function, 0, false, &mut memory);
    set_response_kind(&mut function, 0, true, &mut memory);
    let FunctionKind::Standard { deviance, .. } = &function.kind else {
        panic!("Standard once more");
    };
    assert_eq!(*deviance, Some(2.5));
}

#[test]
fn skipping_the_wait_at_the_ends_round_trips_and_is_counted_once() {
    let mut function = standard(None, None);
    assert!(!response(&function).unwrap().at_limits);
    set_at_limits(&mut function, true);
    assert!(response(&function).unwrap().at_limits);
    // Off again is stored as "left out", the engine's own reading of it: no key in the file.
    set_at_limits(&mut function, false);
    let FunctionKind::Standard { ignore_hysteresis_at_limits, .. } = &function.kind else {
        panic!("still Standard");
    };
    assert_eq!(*ignore_hysteresis_at_limits, None);

    // The example config has the switch on; switching it off is one unsaved change, and
    // switching it back on is none.
    let saved = Config::example();
    let mut edit = saved.clone();
    assert!(pending(&saved, &edit).is_empty());
    set_at_limits(&mut edit.profiles[0].function, false);
    let changes = pending(&saved, &edit);
    assert_eq!(changes.total(), 1);
    set_at_limits(&mut edit.profiles[0].function, true);
    assert!(pending(&saved, &edit).is_empty());
}
#[test]
fn the_ends_switch_survives_the_direct_smoothed_round_trip() {
    let mut memory = ResponseMemory::default();
    let mut function = standard(None, None);
    set_at_limits(&mut function, true);
    set_response_kind(&mut function, 0, false, &mut memory);
    assert_eq!(function.kind, FunctionKind::Identity);
    assert_eq!((function.step_size_min, function.step_size_max), (1, 100));
    set_response_kind(&mut function, 0, true, &mut memory);
    assert!(response(&function).unwrap().at_limits, "the round trip kept the switch");
}

// ---- the curve editor -------------------------------------------------------------------------

#[test]
fn the_axis_holds_every_point_and_ends_at_a_hundred_by_default() {
    assert_eq!(temp_axis(&[]), (20.0, 100.0));
    assert_eq!(temp_axis(&[(20.0, 30), (98.0, 100)]), (20.0, 100.0));
    assert_eq!(temp_axis(&[(20.0, 30), (105.0, 100)]), (20.0, 120.0));
    assert_eq!(temp_axis(&[(12.0, 30), (90.0, 100)]), (10.0, 100.0));
}

/// The temperature field reaches the whole 0..150 the field allows: a point typed outside the
/// drawn axis widens the axis ([`temp_axis`]) instead of being pulled into it, and stays
/// strictly between its neighbours.
#[test]
fn the_temperature_field_reaches_0_and_150() {
    let points = vec![(20.0, 30), (50.0, 40), (90.0, 60)];
    let (lo, hi) = (TEMP_FIELD_MIN, TEMP_FIELD_MAX);
    assert_eq!(drag_point_in(&points, 0, 0.0, 30.0, lo, hi), (0.0, 30));
    assert_eq!(drag_point_in(&points, 2, 150.0, 60.0, lo, hi), (150.0, 60));
    // Sorted between the neighbours still holds: the middle one cannot cross either end.
    assert_eq!(drag_point_in(&points, 1, 0.0, 40.0, lo, hi).0, 20.5);
    assert_eq!(drag_point_in(&points, 1, 150.0, 40.0, lo, hi).0, 89.5);
    // And the axis widens to hold what the field allowed.
    let widened = vec![(0.0, 30), (50.0, 40), (150.0, 60)];
    assert_eq!(temp_axis(&widened), (0.0, 160.0));
}

#[test]
fn a_profile_opens_on_the_point_nearest_the_live_temperature() {
    let points = vec![(20.0, 30), (50.0, 30), (60.0, 35), (70.0, 45)];
    assert_eq!(nearest_point(&points, 68.0), Some(3));
    assert_eq!(nearest_point(&points, 56.0), Some(2));
    // A tie goes to the earlier point.
    assert_eq!(nearest_point(&points, 55.0), Some(1));
    assert_eq!(nearest_point(&points, f32::NAN), Some(3));
    assert_eq!(nearest_point(&[], 55.0), None);
}

#[test]
fn the_editors_own_axis_clamps_to_it() {
    let points = vec![(20.0, 30), (100.0, 90)];
    // On the graph's axis (20..100) a drag stays inside it; the plain editor would allow 110.
    assert_eq!(drag_point_in(&points, 1, 130.0, 50.0, 20.0, 100.0).0, 100.0);
    assert_eq!(drag_point(&points, 1, 130.0, 50.0).0, 110.0);
    assert_eq!(insert_point_in(&points, 140.0, 50.0, 20.0, 120.0), Some((2, (120.0, 50))));
    assert_eq!(insert_point(&points, 140.0, 50.0), Some((2, (TEMP_MAX, 50))));
    let plot = Rect::new(100.0, 100.0, 400.0, 200.0);
    let (x, y) = (x_of_temp_in(60.0, plot, 20.0, 100.0), y_of_duty(50, plot));
    assert_eq!(point_at_in(&[(60.0, 50)], plot, x, y, 20.0, 100.0), Some(0));
    assert_eq!(point_at(&[(60.0, 50)], plot, x, y), None);
    assert!((temp_of_x_in(x, plot, 20.0, 100.0) - 60.0).abs() < 1e-4);
}

#[test]
fn axes_map_both_ways() {
    assert_eq!(x_of_temp(TEMP_MIN, PLOT), PLOT.x);
    assert_eq!(x_of_temp(TEMP_MAX, PLOT), PLOT.right());
    assert_eq!(y_of_duty(0, PLOT), PLOT.bottom());
    assert_eq!(y_of_duty(100, PLOT), PLOT.y);
    assert!((temp_of_x(x_of_temp(65.0, PLOT), PLOT) - 65.0).abs() < 1e-4);
    assert!((duty_of_y(y_of_duty(40, PLOT), PLOT) - 40.0).abs() < 1e-4);
    assert_eq!(temp_of_x(0.0, Rect::default()), TEMP_MIN);
    assert_eq!(duty_of_y(0.0, Rect::default()), 0.0);
}

#[test]
fn snapping_is_half_a_degree_and_one_percent() {
    assert_eq!(snap_temp(30.24), 30.0);
    assert_eq!(snap_temp(30.26), 30.5);
    assert_eq!(snap_temp(-3.0), -3.0);
    assert_eq!(snap_duty(33.4), 33);
    assert_eq!(snap_duty(33.5), 34);
    assert_eq!(snap_duty(-5.0), 0);
    assert_eq!(snap_duty(140.0), 100);
}

#[test]
fn drag_keeps_duty_in_range_and_snapped() {
    let points = vec![(30.0, 30), (60.0, 40), (90.0, 60)];
    let (t, d) = drag_point(&points, 1, 50.0, 250.0);
    assert_eq!((t, d), (50.0, 100));
    let (t, d) = drag_point(&points, 1, 50.0, -20.0);
    assert_eq!((t, d), (50.0, 0));
    let (t, d) = drag_point(&points, 1, 52.34, 47.6);
    assert_eq!((t, d), (52.5, 48));
}

#[test]
fn drag_keeps_temperatures_strictly_increasing() {
    let points = vec![(30.0, 30), (60.0, 40), (60.5, 60)];
    // onto the left neighbour: clamped half a degree past it
    assert_eq!(drag_point(&points, 1, 10.0, 40.0).0, 30.5);
    // onto the right neighbour: clamped half a degree before it
    assert_eq!(drag_point(&points, 1, 100.0, 40.0).0, 60.0);
    // neighbours closer than the snap grid: no room, the point stays
    let tight = vec![(60.0, 40), (60.5, 50), (61.0, 60)];
    assert_eq!(drag_point(&tight, 1, 30.0, 10.0).0, 60.5);
    // the first and last points may only move inward on one side
    let ends = vec![(30.0, 20), (80.0, 50)];
    assert_eq!(drag_point(&ends, 0, 10.0, 20.0).0, 20.0);
    assert_eq!(drag_point(&ends, 0, 95.0, 20.0).0, 79.5);
    assert_eq!(drag_point(&ends, 1, 120.0, 50.0).0, 110.0);
    assert_eq!(drag_point(&ends, 1, 10.0, 50.0).0, 30.5);
}

#[test]
fn dragging_an_out_of_range_point_keeps_the_list() {
    let points = vec![(30.0, 30), (60.0, 40)];
    assert_eq!(drag_point(&points, 5, 40.0, 40.0), (TEMP_MIN, 0));
}

#[test]
fn points_are_hit_by_the_pointer() {
    let points = vec![(30.0, 30), (60.0, 40), (90.0, 60)];
    let x = x_of_temp(60.0, PLOT);
    let y = y_of_duty(40, PLOT);
    assert_eq!(point_at(&points, PLOT, x, y), Some(1));
    assert_eq!(point_at(&points, PLOT, x + 10.0, y), None);
    assert_eq!(point_at(&points, PLOT, x + 7.0, y), Some(1));
}

#[test]
fn adding_needs_room_between_the_neighbours() {
    let points = vec![(30.0, 30), (90.0, 60)];
    assert_eq!(insert_point(&points, 55.4, 44.6), Some((1, (55.5, 45))));
    // on an existing point's temperature: refused
    assert_eq!(insert_point(&points, 30.0, 30.0), None);
    assert_eq!(insert_point(&points, 90.0, 60.0), None);
    // between two points that are half a degree apart: no room
    let tight = vec![(60.0, 40), (60.5, 60)];
    assert_eq!(insert_point(&tight, 60.25, 50.0), None);
    // outside the plot's range, snapped onto its edges
    assert_eq!(insert_point(&points, 5.0, 10.0), Some((0, (TEMP_MIN, 10))));
    assert_eq!(insert_point(&points, 150.0, 10.0), Some((2, (TEMP_MAX, 10))));
}

#[test]
fn removing_keeps_at_least_two_points() {
    let points = vec![(30.0, 30), (60.0, 40), (90.0, 60)];
    assert_eq!(remove_point(&points, 1), Some(vec![(30.0, 30), (90.0, 60)]));
    let two = vec![(30.0, 30), (90.0, 60)];
    assert_eq!(remove_point(&two, 0), None);
    assert_eq!(remove_point(&points, 9), None);
}

#[test]
fn the_curve_holds_flat_past_its_ends() {
    let points = vec![(30.0, 25), (60.0, 50), (90.0, 75)];
    assert_eq!(duty_at(&points, 10.0), 25.0);
    assert_eq!(duty_at(&points, 120.0), 75.0);
    assert_eq!(duty_at(&points, 45.0), 37.5);
    assert!(duty_at(&points, f32::NAN).is_nan());
    assert!(duty_at(&[], 40.0).is_nan());
}

#[test]
fn a_profile_sensor_reads_builtin_and_custom_sensors() {
    let mut status = StatusBlock {
        cpu_package: 50.0,
        gpu_core: 60.0,
        sensor_count: 1,
        ..StatusBlock::default()
    };
    let mut name = [0u8; NAME_LEN];
    write_padded(&mut name, "Case Temp");
    status.sensors[0] = SensorValue { name, value: 33.0 };
    assert_eq!(sensor_value(&status, "cpu_package"), 50.0);
    assert_eq!(sensor_value(&status, "gpu_core"), 60.0);
    assert_eq!(sensor_value(&status, "Case Temp"), 33.0);
    assert!(sensor_value(&status, "Nope").is_nan());
    assert_eq!(MAX_SENSORS, 16);
    assert_eq!(TEXT_LEN, 256);
}

// ---- small shared rules -----------------------------------------------------------------------

#[test]
fn wheel_notches_split_whole_turns_from_touchpad_fractions() {
    // One whole notch, nothing kept.
    assert_eq!(wheel_notches(WHEEL_LINE, 0.0), (1.0, 0.0));
    // A wheel notch the other way.
    assert_eq!(wheel_notches(-WHEEL_LINE, 0.0), (-1.0, 0.0));
    // Half a notch (a touchpad): nothing to step yet, the half is kept.
    assert_eq!(wheel_notches(WHEEL_LINE / 2.0, 0.0), (0.0, 0.5));
    // The kept half completes the next notch.
    assert_eq!(wheel_notches(WHEEL_LINE / 2.0, 0.5), (1.0, 0.0));
    // A fast wheel turn of several lines at once: one step, not forty-eight.
    assert_eq!(wheel_notches(120.0, 0.0), (2.0, 0.5));
    assert_eq!(wheel_notches(0.0, 0.0), (0.0, 0.0));
    // A delta that is not a number steps nothing and poisons nothing.
    assert_eq!(wheel_notches(f32::NAN, 0.0), (0.0, 0.0));
}

#[test]
fn every_header_gets_an_entry_to_edit() {
    let expanded = expand_channels(Config::example().channels, Some(TEST_BOARD));
    assert_eq!(expanded.len(), TEST_BOARD.headers.len());
    for (i, c) in expanded.iter().enumerate() {
        assert_eq!(c.index, i as u8);
    }
    // a config listing only two channels: the rest become BIOS rows
    let spare = expand_channels(vec![Channel {
        index: 5,
        name: "Rear".into(),
        profile: None,
        min_duty: 0,
        start_duty: 0, start_duration_ms: 0, stop_duty: 0, case_fan: false,
        tach: true,
    }], Some(TEST_BOARD));
    assert_eq!(spare.len(), TEST_BOARD.headers.len());
    assert_eq!(spare[5].name, "Rear");
    assert_eq!(spare[0].name, "Channel 0");
    assert_eq!(spare[0].profile, None);
}

#[test]
fn the_pump_keeps_its_floor() {
    assert_eq!(TEST_BOARD.headers[1].min_duty(), PUMP_MIN_DUTY);
    assert_eq!(TEST_BOARD.headers[0].min_duty(), 0);
}

// ---- the page grids ---------------------------------------------------------------------------

#[test]
fn the_grids_stay_inside_the_window() {
    assert_eq!(content_rect(W, H), Rect::new(RAIL, TITLE, W - RAIL, H - TITLE));
    assert_eq!(content_rect(MIN_W, MIN_H), Rect::new(200.0, 48.0, 660.0, 552.0));
    assert_eq!(page_width(W), 852.0);
    assert_eq!(page_width(MIN_W), 612.0);
    assert_eq!(page_width(100.0), 0.0);
    assert_eq!(footer_top(H), 664.0);
    assert_eq!(footer_top(MIN_H), 544.0);
}

#[test]
fn rectangles_overlap_and_unite() {
    let a = Rect::new(0.0, 0.0, 10.0, 10.0);
    let b = Rect::new(5.0, 5.0, 10.0, 10.0);
    let c = Rect::new(10.0, 0.0, 5.0, 5.0);
    assert!(overlaps(a, b));
    // Touching edges share no pixel.
    assert!(!overlaps(a, c));
    assert!(!overlaps(a, Rect::new(0.0, 10.0, 5.0, 5.0)));
    assert_eq!(union(a, b), Rect::new(0.0, 0.0, 15.0, 15.0));
}

#[test]
fn the_tiles_are_roomy_in_the_default_window_and_compact_in_the_least() {
    // 1100 x 720: the room under the heading is 598 tall (720 - 48 - 24 - 50).
    let plan = tile_plan(852.0, 598.0, 4, TEST_BOARD.headers.len());
    assert_eq!((plan.big_h, plan.small_h, plan.gap, plan.cols, plan.tight), (100.0, 88.0, 10.0, 4, false));
    // The same window with a banner: still roomy, as the mockup with a lost sensor is.
    let plan = tile_plan(852.0, 598.0 - 94.0 - 10.0, 4, TEST_BOARD.headers.len());
    assert_eq!((plan.big_h, plan.small_h, plan.cols, plan.tight), (100.0, 88.0, 4, false));
    // 860 x 600: compact tiles in two columns.
    let plan = tile_plan(612.0, 478.0, 4, TEST_BOARD.headers.len());
    assert_eq!((plan.big_h, plan.small_h, plan.gap, plan.cols, plan.tight), (76.0, 64.0, 8.0, 2, false));
    // With a banner there is no room for those: tight tiles in four columns.
    let plan = tile_plan(612.0, 478.0 - 93.0 - 10.0, 4, TEST_BOARD.headers.len());
    assert_eq!((plan.big_h, plan.small_h, plan.cols, plan.tight), (60.0, 62.0, 4, true));
    // More than four sensors take four columns as soon as they can.
    assert_eq!(tile_plan(852.0, 598.0, 5, TEST_BOARD.headers.len()).cols, 4);
    assert_eq!(tile_plan(612.0, 478.0, 5, TEST_BOARD.headers.len()).cols, 4);
    // Whatever happens, the tight tiles leave the fan card its rows at the least size.
    let tight = tile_plan(612.0, 375.0, 4, TEST_BOARD.headers.len());
    assert!(tight.big_h + tight.gap + tight.small_h + tight.gap <= 375.0 - fan_min(TEST_BOARD.headers.len()));
    assert_eq!(fan_min(TEST_BOARD.headers.len()), 206.0);
}

#[test]
fn the_tiles_need_no_second_row_without_sensors() {
    let plan = tile_plan(852.0, 598.0, 0, TEST_BOARD.headers.len());
    assert_eq!((plan.big_h, plan.small_h, plan.cols), (100.0, 88.0, 4));
    assert!(plan.big_h + plan.gap <= 598.0 - fan_min(TEST_BOARD.headers.len()));
    // A window too short for anything keeps the least tiles and lets the card clip.
    assert!(tile_plan(612.0, 0.0, 16, TEST_BOARD.headers.len()).tight);
}

#[test]
fn the_fan_rows_take_what_the_card_leaves() {
    // The default window's card: 390 tall, two-line rows of 42 (and room to spare).
    let grid = fan_grid(Rect::new(224.0, 306.0, 852.0, 390.0), 8);
    assert_eq!((grid.head_h, grid.row_h, grid.two_line, grid.compact), (34.0, 42.0, true, false));
    assert_eq!(grid.rows_y, 340.0);
    // The least window's card: 250 tall, one-line rows of 27.5.
    let grid = fan_grid(Rect::new(224.0, 326.0, 612.0, 250.0), 8);
    assert_eq!((grid.head_h, grid.row_h, grid.two_line, grid.compact), (24.0, 27.5, false, true));
    // A card too short for its rows keeps one-line rows and lets the card clip them.
    let grid = fan_grid(Rect::new(224.0, 400.0, 612.0, 120.0), 8);
    assert_eq!(grid.row_h, 18.0);
}

#[test]
fn the_fan_rows_columns_do_not_overlap() {
    for width in [612.0, 852.0, 1200.0] {
        let row = Rect::new(240.0, 0.0, width - 32.0, 30.0);
        let cols = fan_cols(row);
        assert_eq!(cols.chip_x, row.x + 30.0 + cols.name_w);
        assert!(cols.chip_x + cols.chip_w < cols.bar_x, "{cols:?}");
        assert!(cols.bar_w > 100.0, "{cols:?}");
        // The duty's number ("100 %") has its 56 px between the bar and its right edge.
        assert!(cols.bar_x + cols.bar_w <= cols.pct_r - 56.0 + 0.5, "{cols:?}");
        // The speed's column ("1327 rpm") fits between the duty and the chevron.
        assert!(cols.pct_r < cols.rpm_r - 60.0, "{cols:?}");
        assert!(cols.rpm_r < row.right(), "{cols:?}");
        assert!(cols.name_w >= 120.0 && cols.chip_w >= 128.0, "{cols:?}");
    }
    let cols = fan_cols(Rect::new(240.0, 0.0, 820.0, 30.0));
    assert_eq!((cols.chip_x, cols.bar_x, cols.pct_r, cols.rpm_r), (438.0, 618.0, 962.0, 1042.0));
}

#[test]
fn the_fans_page_columns_leave_room_for_the_identify_button() {
    for (left, width) in [(224.0, 612.0), (224.0, 852.0)] {
        let cols = fans_cols(left, width);
        assert!(cols.rpm_r < left + width);
        let button = identify_rect(&cols, 300.0, 109.0).unwrap();
        assert!(button.x > cols.min_x + cols.min_w + 16.0, "{button:?}");
        let reading = reading_rect(&cols, Rect::new(0.0, 286.0, 10.0, 28.0));
        assert!(button.right() < cols.tach_x);
        assert!(cols.tach_x + cols.tach_w <= reading.x, "{cols:?} {reading:?}");
        assert_eq!(reading.right(), cols.rpm_r);
        assert!(!overlaps(button, reading));
    }
    // A button too wide for the row is not shown rather than crowding the minimum field.
    let cols = fans_cols(224.0, 612.0);
    assert!(identify_rect(&cols, 300.0, 400.0).is_none());
}

#[test]
fn the_fans_page_grid_has_a_tach_column_at_both_sizes() {
    let cols = fans_cols(224.0, 852.0);
    assert_eq!((cols.name_x, cols.name_w, cols.prof_x, cols.prof_w, cols.min_x), (246.0, 146.0, 404.0, 146.0, 562.0));
    assert_eq!(cols.rpm_r, 1046.0);
    assert!(!cols.compact);
    let cols = fans_cols(224.0, 612.0);
    assert_eq!((cols.name_x, cols.name_w, cols.prof_x, cols.prof_w, cols.min_x), (246.0, 105.0, 359.0, 108.0, 475.0));
    assert_eq!(cols.rpm_r, 806.0);
    assert!(cols.compact);
}

#[test]
fn the_board_has_eight_headers_and_the_pages_their_names() {
    assert_eq!(TEST_BOARD.headers.len(), 8);
    assert_eq!(TEST_BOARD.headers[0].name, "CPU_FAN");
    assert_eq!(TEST_BOARD.headers[7].name, "SYS_FAN6");
    assert!(TEST_BOARD.headers.get(8).is_none());
    assert_eq!(spare_name(3), "Channel 3");
    let labels: Vec<&str> = Page::ALL.iter().map(|page| page.label()).collect();
    assert_eq!(labels, ["Overview", "Curves", "Sensors", "Fans", "Settings"]);
    assert_eq!(Page::Fans.index(), 3);
    assert!(!Page::Overview.edits());
    assert!(!Page::Settings.edits());
    assert!(Page::Curves.edits() && Page::Sensors.edits() && Page::Fans.edits());
    assert!(TEST_BOARD.name.contains("Z790"));
}

#[test]
fn gpu_assignment_is_pending_and_lists_the_controlled_device() {
    let mut config = Config::generic();
    config.channels.clear();
    config.profiles[0].sensor = "gpu_core".into();
    let before = config.clone();
    config.nvidia_profile = Some(config.profiles[0].name.clone());
    assert!(!pending(&before, &config).is_empty());
    assert_eq!(profiles_in_use(&config), [0]);
    assert_eq!(fans_of(&config, &config.profiles[0].name), ["NVIDIA GPU 0"]);
}
