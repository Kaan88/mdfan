use super::*;
use crate::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
use crate::config::{FanGroup, PUMP_MIN_DUTY, TraySensor};
use crate::cooling_map::LoadMap;

fn reading(duty: u8, cpu: f32, gpu: Option<f32>) -> Reading {
    Reading { duty, cpu, gpu, rpm: None, settled: true, seconds: 90 }
}

/// Readings as (duty, CPU, GPU).
fn group(name: &str, headers: &[u8], readings: &[(u8, f32, f32)]) -> GroupMap {
    let readings = readings.iter().map(|&(duty, cpu, gpu)| reading(duty, cpu, Some(gpu))).collect();
    GroupMap { name: name.into(), headers: headers.to_vec(), readings, limited: false }
}

fn limited(group: GroupMap) -> GroupMap {
    GroupMap { limited: true, ..group }
}

fn maps(loads: Vec<(&str, Vec<GroupMap>)>) -> Maps {
    let mut maps = Maps::new(BOARD);
    for (load, groups) in loads {
        maps.set(LoadMap { load: load.into(), unix_s: 1, limit_c: 90.0, groups });
    }
    maps
}

fn fan(index: u8, min_duty: u8, stops: bool) -> Fan {
    Fan {
        index, header: BOARD.headers[usize::from(index)].name.into(), max_rpm: 1500, min_duty, min_rpm: 500, stopped_at: stops.then(|| min_duty - 1),
        start_duty: stops.then_some(min_duty + 5), start_ms: if stops { 2_040 } else { 0 }, table: vec![(100, 1500), (min_duty, 500)], unix_s: 0,
    }
}

/// The CPU's fan cools the CPU, SYS_FAN1 the GPU, SYS_FAN3 and the pump next to nothing.
/// SYS_FAN2 is not mapped.
fn typical() -> Maps {
    maps(vec![
        ("CPU load", vec![
            group("CPU", &[0], &[(100, 70.0, 52.0), (80, 71.5, 52.0), (60, 75.0, 52.0), (40, 81.0, 52.0)]),
            group("Pump", &[1], &[(100, 70.0, 52.0), (75, 70.2, 52.0), (50, 70.8, 52.0)]),
            group("Front", &[2], &[(100, 70.0, 52.0), (65, 70.3, 52.2), (30, 71.0, 53.0)]),
            group("Top", &[4], &[(100, 70.0, 52.0), (65, 70.1, 52.0), (30, 70.4, 52.1)]),
        ]),
        ("GPU load", vec![
            group("CPU", &[0], &[(100, 50.0, 65.0), (80, 50.4, 65.0), (60, 51.6, 65.1), (40, 54.0, 65.3)]),
            group("Pump", &[1], &[(100, 50.0, 65.0), (75, 50.1, 65.0), (50, 50.4, 65.0)]),
            group("Front", &[2], &[(100, 50.0, 65.0), (65, 50.4, 68.0), (30, 51.2, 76.0)]),
            group("Top", &[4], &[(100, 50.0, 65.0), (65, 50.0, 65.1), (30, 50.2, 65.4)]),
        ]),
    ])
}

fn profile(config: &Config, index: u8) -> &Profile {
    let name = config.profile_for(channel(config, index).unwrap()).unwrap();
    config.profiles.iter().find(|profile| profile.name == *name).unwrap()
}

/// The curve's own duty, before a minimum or a stop duty.
fn curve_at(config: &Config, index: u8, temp: f32) -> f32 {
    Shape { points: profile(config, index).speed_profile.clone(), stop: 0 }.duty_at(temp)
}

/// What a profile's sensor reads at these temperatures, averages settled.
fn sensed(config: &Config, sensor: &str, cpu: f32, gpu: Option<f32>) -> f32 {
    match sensor {
        SOURCE_CPU_PACKAGE => cpu,
        SOURCE_GPU_CORE => gpu.expect("it follows a GPU that is not there"),
        name => match &config.sensors.iter().find(|sensor| sensor.name == name).unwrap().kind {
            SensorKind::TimeAverage { source, .. } => sensed(config, source, cpu, gpu),
            SensorKind::Mix { mix_function: MixFunction::Max, sources } => {
                sources.iter().map(|source| sensed(config, source, cpu, gpu)).fold(f32::NEG_INFINITY, f32::max)
            }
            other => panic!("not a generated sensor: {other:?}"),
        },
    }
}

/// What holds for every generated configuration, however strange the map.
fn check(config: &Config, calibrations: &Calibrations, maps: &Maps, presets: &[Preset]) {
    assert_eq!(presets.iter().map(|preset| preset.style).collect::<Vec<_>>(), Style::ALL);
    let mapped: BTreeSet<u8> = maps.loads().iter().flat_map(|map| &map.groups).flat_map(|group| group.headers.clone()).collect();
    for preset in presets {
        let (new, style) = (&preset.config, preset.style);
        new.validate_for_board(Some(BOARD)).unwrap();
        assert_eq!(Config::from_toml_for_board(&new.to_toml(), Some(BOARD)).unwrap(), *new, "survives being saved");
        assert_eq!(new.channels.len(), config.channels.len());
        for old in config.channels.iter().filter(|channel| !mapped.contains(&channel.index)) {
            assert_eq!(channel(new, old.index), Some(old));
            assert_eq!(new.profile_for(old), config.profile_for(old));
        }
        for &index in &mapped {
            let (kind, minimum) = role(BOARD, config, index).unwrap();
            let (before, after) = (channel(config, index).unwrap(), channel(new, index).unwrap());
            let points = &profile(new, index).speed_profile;
            let what = format!("{style:?}, header {index}: {points:?}");
            assert!(points.windows(2).all(|pair| pair[0].0 < pair[1].0 && pair[0].1 <= pair[1].1), "it falls. {what}");
            let last = points.last().unwrap();
            assert!(last.1 == 100 && last.0 <= LAST_C, "no full duty in time. {what}");
            let known = calibrations.fan(usize::from(index));
            if after.stop_duty > 0 {
                let known = known.expect("an unknown fan is stopped");
                assert!(style == Style::Silent && kind == Role::Case && known.stops() && before.min_duty == 0, "{what}");
                assert!(after.stop_duty >= known.min_duty && after.start_duty >= known.start_duty.unwrap(), "{what}");
                let start = points.iter().find(|point| point.1 >= after.stop_duty).unwrap().0;
                assert!((LOWEST_START_C..=START_C).contains(&start), "starts at {start}. {what}");
            } else {
                let least = known.map_or(0, |known| known.min_duty).max(minimum).max(before.min_duty);
                assert!(points[0].1 >= least && after.min_duty >= least, "below {least}%. {what}");
                assert!(kind != Role::Pump || after.min_duty >= PUMP_MIN_DUTY, "{what}");
                assert!(kind != Role::Cpu || after.min_duty >= CPU_FAN_DUTY, "{what}");
            }
            // A load too hot for any lower duty gets full duty from every fan that follows what is hot.
            for map in maps.loads() {
                for group in map.groups.iter().filter(|group| group.headers.contains(&index) && group.limited && group.readings.len() == 1) {
                    let hot = |temp: f32| if temp >= map.limit_c - TOLERANCE_C { temp } else { 0.0 };
                    let reading = &group.readings[0];
                    let temp = sensed(new, &profile(new, index).sensor, hot(reading.cpu), reading.gpu.map(hot));
                    assert!(temp <= 0.0 || curve_at(new, index, temp) == 100.0, "too little at {temp}. {what}");
                }
            }
        }
        assert_eq!(preset.expected.iter().map(|expected| expected.load.as_str()).collect::<Vec<_>>(),
            maps.loads().iter().map(|map| map.load.as_str()).collect::<Vec<_>>());
        for (expected, map) in preset.expected.iter().zip(maps.loads()) {
            let hottest = |value: &dyn Fn(&Reading) -> Option<f32>| {
                map.groups.iter().filter_map(|group| value(&group.readings[0])).fold(f32::NEG_INFINITY, f32::max)
            };
            assert!(expected.cpu.is_finite() && expected.gpu.is_none_or(f32::is_finite), "{style:?}: {expected:?}");
            // Each group may stop at its knee, where it is within the tolerance.
            let slack = SILENT_SLACK_C.max(map.groups.len() as f32 * TOLERANCE_C) + 1.0;
            let over = |temp: f32, best: f32| temp > (map.limit_c - LIMIT_MARGIN_C + 1.0).max(best + slack);
            assert!(!over(expected.cpu, hottest(&|reading| Some(reading.cpu))), "{style:?}: {expected:?} of {map:?}");
            assert!(!expected.gpu.is_some_and(|gpu| over(gpu, hottest(&|reading| reading.gpu))), "{style:?}: {expected:?} of {map:?}");
            assert!((0.0..=100.0).contains(&expected.duty), "{expected:?}");
        }
        assert!(!preset.notes.is_empty() && preset.notes.iter().all(|note| !note.contains("NaN") && !note.contains("inf ")), "{:?}", preset.notes);
    }
}

#[test]
fn each_group_follows_what_it_was_seen_to_cool() {
    let config = Config::example();
    let maps = typical();
    let presets = generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap();
    check(&config, &Calibrations::new(BOARD), &maps, &presets);
    for preset in &presets {
        let new = &preset.config;
        let sensors = [0, 1, 2, 4].map(|index| profile(new, index).sensor.as_str());
        assert_eq!(sensors, [SOURCE_CPU_PACKAGE, "CPU Avg", "GPU Avg", "Case Temp"]);
        assert_eq!(new.sensors, config.sensors, "the ones it needs are there already");
        // Header 3 was not mapped and keeps the profile the others had.
        assert_eq!(new.profile_for(&new.channels[3]), config.profile_for(&config.channels[3]));
        let names: Vec<&str> = new.profiles.iter().map(|profile| profile.name.as_str()).collect();
        assert_eq!(names, ["Case", &config.channels[0].name, &config.channels[1].name, &config.channels[2].name, &config.channels[4].name]);
        assert!(preset.notes.len() >= 4, "{:?}", preset.notes);
    }
    // Cooler and faster from style to style, by enough to notice between the ends.
    for ((silent, balanced), cool) in presets[0].expected.iter().zip(&presets[1].expected).zip(&presets[2].expected) {
        for (quiet, fast) in [(silent, balanced), (balanced, cool)] {
            assert!(quiet.duty <= fast.duty && quiet.cpu >= fast.cpu && quiet.gpu >= fast.gpu, "{quiet:?} and {fast:?}");
        }
        assert!(cool.duty - silent.duty >= 10.0, "{silent:?} and {cool:?}");
    }
    // Speed that did nothing is not used in any style, short of the emergency.
    for preset in &presets {
        assert_eq!(curve_at(&preset.config, 4, 70.0), 30.0, "{:?}", profile(&preset.config, 4).speed_profile);
    }
}

#[test]
fn a_load_the_fans_cannot_hold_gets_full_duty_alone_and_beside_others() {
    let config = Config::example();
    let hot = |temp: f32| ("Render", [0, 1, 2, 4].map(|index| limited(group("Any", &[index], &[(100, temp, 50.0)]))).to_vec());
    for temp in [86.0, 92.0, 96.0, 99.0, 104.0] {
        let alone = maps(vec![hot(temp)]);
        let mut beside = typical();
        beside.set(alone.loads()[0].clone());
        for maps in [&alone, &beside] {
            let presets = generate(BOARD, &config, &Calibrations::new(BOARD), maps).unwrap();
            check(&config, &Calibrations::new(BOARD), maps, &presets);
            for preset in &presets {
                let render = preset.expected.iter().find(|expected| expected.load == "Render").unwrap();
                assert_eq!((render.cpu.round(), render.duty), (temp, 100.0), "{:?}", preset.style);
                assert!(preset.notes[0].contains("with every fan at full speed"), "{}", preset.notes[0]);
            }
        }
        // The other loads keep their quiet speeds.
        let quiet = generate(BOARD, &config, &Calibrations::new(BOARD), &beside).unwrap();
        assert!(quiet[0].expected[0].duty < 70.0, "{:?}", quiet[0].expected);
    }
}

#[test]
fn only_silent_stops_fans_and_only_those_that_start_again() {
    let mut config = Config::example();
    for channel in &mut config.channels {
        channel.min_duty = if channel.index == 1 { 50 } else { 0 };
    }
    let mut calibrations = Calibrations::new(BOARD);
    calibrations.set(fan(0, 25, true));
    calibrations.set(fan(1, 20, true));
    calibrations.set(fan(2, 28, true));
    calibrations.set(fan(4, 15, false));
    let maps = typical();
    let presets = generate(BOARD, &config, &calibrations, &maps).unwrap();
    check(&config, &calibrations, &maps, &presets);
    let stops = |preset: &Preset| [0, 1, 2, 4].map(|index| channel(&preset.config, index).unwrap().stop_duty);
    assert_eq!(presets.iter().map(stops).collect::<Vec<_>>(), [[0, 0, 28, 0], [0; 4], [0; 4]]);
    for preset in &presets {
        let front = channel(&preset.config, 2).unwrap();
        assert_eq!((front.start_duty, front.start_duration_ms), (33, START_MS), "the BIOS may have stopped it");
    }
    assert!(presets[0].notes.iter().any(|note| note.contains("off while cool, 28% from")), "{:?}", presets[0].notes);

    // A minimum the user set is kept.
    config.channels[2].min_duty = 35;
    let presets = generate(BOARD, &config, &calibrations, &maps).unwrap();
    check(&config, &calibrations, &maps, &presets);
    assert_eq!(stops(&presets[0]), [0; 4]);
    assert_eq!(channel(&presets[0].config, 2).unwrap().min_duty, 35);
    assert!(!presets[0].notes.iter().any(|note| note.contains("if its minimum duty were 0%")));
}

#[test]
fn everything_the_map_does_not_cover_stays_as_it_was() {
    let mut config = Config::example();
    config.fan_layout.push(FanGroup { name: Some("Chassis".into()), members: vec![2, 4], profile: Some("Case".into()), color: Some("#336699".into()) });
    config.channels[2].profile = None;
    config.channels[4].profile = None;
    // The GPU's own fans and the CPU's fan share a profile.
    config.profiles[0].sensor = SOURCE_GPU_CORE.into();
    config.nvidia_profile = Some(config.profiles[0].name.clone());
    assert_eq!(config.channels[0].profile, config.nvidia_profile);
    config.tray_sensors.push(TraySensor { source: "GPU Avg".into(), color: "#FF0000".into() });
    config.validate_for_board(Some(BOARD)).unwrap();
    let readings = [(100, 70.0, 65.0), (60, 72.0, 70.0), (30, 74.0, 78.0)];
    let grouped = maps(vec![("Both", vec![group("Old name", &[4, 2], &readings), group("CPU", &[0], &[(100, 70.0, 65.0), (40, 80.0, 65.0)])])]);
    let presets = generate(BOARD, &config, &Calibrations::new(BOARD), &grouped).unwrap();
    check(&config, &Calibrations::new(BOARD), &grouped, &presets);
    for Preset { config: new, .. } in &presets {
        assert_eq!((&new.nvidia_profile, &new.tray_sensors, &new.sensors), (&config.nvidia_profile, &config.tray_sensors, &config.sensors));
        // The GPU's own fans still use the CPU's old profile, so it stays and the new one is numbered.
        assert!(new.profiles.contains(&config.profiles[0]));
        assert_ne!(profile(new, 0).name, config.profiles[0].name);
        let chassis = new.fan_group(2).unwrap();
        assert_eq!((chassis.name.as_deref(), chassis.members.as_slice(), chassis.color.as_deref()), (Some("Chassis"), &[2, 4][..], Some("#336699")));
        assert_eq!(chassis.profile.as_deref(), Some("Chassis"));
        assert_eq!(profile(new, 2), profile(new, 4));
    }

    // A map measured while the fans were grouped otherwise says so and leaves them alone.
    let apart = maps(vec![("Both", vec![group("Front", &[2], &readings), group("CPU", &[0], &readings)])]);
    let presets = generate(BOARD, &config, &Calibrations::new(BOARD), &apart).unwrap();
    for Preset { config: new, notes, expected, .. } in &presets {
        assert_eq!(new.fan_layout, config.fan_layout);
        assert_eq!((channel(new, 2), channel(new, 4)), (channel(&config, 2), channel(&config, 4)));
        assert!(notes.iter().any(|note| note.starts_with("Front: keeps its profile")), "{notes:?}");
        assert!(notes.iter().any(|note| note.contains("omits fans with no matching measurements")), "{notes:?} {expected:?}");
    }
}

#[test]
fn new_names_fit_the_limit_and_no_other_name() {
    let taken = ["Fans", "cpu", "CPU 2", "abcdefghijklmnopqrstuvwxyz01234"];
    let name = |wanted: &str| unique_name(wanted, taken.into_iter());
    assert_eq!(name("Rear"), "Rear");
    assert_eq!(name("CPU"), "CPU 3");
    assert_eq!(name("  "), "Fans 2");
    assert_eq!(name("abcdefghijklmnopqrstuvwxyz0123456789"), "abcdefghijklmnopqrstuvwxyz012 2");
    let long = name(&"é".repeat(20));
    assert_eq!((long.len(), long.chars().count()), (30, 15), "cut between characters");
}

#[test]
fn without_a_map_that_fits_nothing_is_generated() {
    let config = Config::example();
    let none = Calibrations::new(BOARD);
    let refused = |config: &Config, maps: &Maps| generate(BOARD, config, &none, maps).unwrap_err();
    assert!(refused(&config, &Maps::new(BOARD)).contains("no cooling map"));
    let mut bios = config.clone();
    for channel in &mut bios.channels {
        channel.profile = None;
    }
    assert!(refused(&bios, &typical()).contains("does not fit"));
}

#[test]
fn the_order_the_groups_were_measured_in_changes_nothing() {
    let config = Config::example();
    let maps = typical();
    let mut turned = Maps::new(BOARD);
    for map in maps.loads().iter().rev() {
        turned.set(LoadMap { groups: map.groups.iter().rev().cloned().collect(), ..map.clone() });
    }
    let of = |maps: &Maps| generate(BOARD, &config, &Calibrations::new(BOARD), maps).unwrap();
    assert!(of(&maps) == of(&turned));
}

fn presets_for(maps: &Maps) -> Vec<Preset> {
    generate(BOARD, &Config::example(), &Calibrations::new(BOARD), maps).unwrap()
}

#[test]
fn each_load_uses_the_fans_that_follow_its_heat() {
    let maps = maps(vec![
        ("CPU load", vec![
            group("CPU", &[0], &[(100, 75., 40.), (60, 76., 40.), (30, 84., 40.)]),
            group("Case", &[2], &[(100, 75., 40.), (75, 76.1, 40.), (30, 76.3, 40.)]),
        ]),
        ("GPU load", vec![
            group("CPU", &[0], &[(100, 48., 78.), (75, 48., 79.1), (30, 48.5, 80.5)]),
            group("Case", &[2], &[(100, 48., 78.), (60, 48., 79.), (30, 48., 86.)]),
        ]),
    ]);
    for preset in presets_for(&maps) {
        assert_eq!(profile(&preset.config, 0).sensor, SOURCE_CPU_PACKAGE);
        assert_eq!(profile(&preset.config, 2).sensor, "GPU Avg");
        assert_eq!(curve_at(&preset.config, 0, 48.), 30.0);
        assert_eq!(curve_at(&preset.config, 2, 40.), 30.0);
        let gpu = preset.expected[1].gpu.unwrap();
        assert!(curve_at(&preset.config, 2, gpu) > 30.0, "{preset:?}");
    }
}

#[test]
fn a_small_rise_by_itself_does_not_speed_up_a_fan_or_select_a_sensor() {
    for rise in [1.3, 1.6, 2.9] {
        let maps = maps(vec![
            ("CPU load", vec![group("Case", &[2], &[(100, 75., 40.), (75, 76.1, 40.), (30, 75. + rise, 40.)])]),
            ("GPU load", vec![group("Case", &[2], &[(100, 50., 70.), (30, 50., 70.5)])]),
        ]);
        for preset in presets_for(&maps) {
            assert_eq!(profile(&preset.config, 2).sensor, "Case Temp");
            assert_eq!(curve_at(&preset.config, 2, 75.), 30.0, "{:?}", profile(&preset.config, 2).speed_profile);
        }
    }
}

#[test]
fn a_dipped_low_duty_cannot_erase_an_earlier_rise() {
    let dipped = group("CPU", &[0], &[(100, 70., 40.), (75, 74., 40.), (50, 78., 40.), (25, 70.8, 40.)]);
    assert_eq!(dipped.effect().unwrap().knee, 100);
    let maps = maps(vec![("CPU load", vec![dipped])]);
    for preset in presets_for(&maps) {
        let notes = preset.notes.join("\n");
        assert!(notes.contains("8.0 °C hotter at 50%"), "{notes}");
        if preset.style != Style::Silent {
            assert!(curve_at(&preset.config, 0, 78.) > 30.0);
        }
        assert!((70.0..=78.0).contains(&preset.expected[0].cpu));
    }
}

#[test]
fn a_partial_sweep_still_records_the_limit_and_reaches_full_by_it() {
    let maps = maps(vec![("Render", vec![limited(group("CPU", &[0], &[(100, 88., 40.), (80, 88.8, 40.)]))])]);
    for preset in presets_for(&maps) {
        assert!(preset.notes.join("\n").contains("reached the temperature limit"));
        assert_eq!(curve_at(&preset.config, 0, 90.), 100.0);
        assert!(curve_at(&preset.config, 0, 88.8) >= 80.0);
    }
}

#[test]
fn a_hot_gpu_reference_does_not_redirect_the_cpu_fan_or_pump() {
    let mut maps = maps(vec![("CPU load", vec![
        group("CPU", &[0], &[(100, 76., 40.), (70, 77., 40.), (30, 87., 40.)]),
        group("Pump", &[1], &[(100, 76., 40.), (60, 79., 40.)]),
    ])]);
    let cpu_only = presets_for(&maps);
    maps.set(LoadMap { load: "GPU load".into(), unix_s: 1, limit_c: 80., groups: [0, 1].map(|index| {
        limited(group("GPU load", &[index], &[(100, 50., 82.)]))
    }).to_vec() });
    for (preset, cpu_only) in presets_for(&maps).iter().zip(cpu_only) {
        for index in [0, 1] {
            let p = profile(&preset.config, index);
            assert_eq!(sensed(&preset.config, &p.sensor, 50., Some(82.)), 50.0);
            assert_eq!(p.speed_profile, profile(&cpu_only.config, index).speed_profile);
        }
    }
}

#[test]
fn timed_out_measurements_are_named() {
    let mut cpu = group("CPU", &[0], &[(100, 70., 40.), (30, 78., 40.)]);
    cpu.readings[1].settled = false;
    for preset in presets_for(&maps(vec![("Render", vec![cpu])])) {
        assert!(preset.notes.iter().any(|note| note.contains("Render") && note.contains("did not settle")));
    }
}

fn gpu_and_cpu_only_loads() -> Maps {
    let gpu = group("Case", &[2], &[(100, 54., 76.), (30, 54., 86.)]);
    let mut cpu = group("Case", &[2], &[(100, 75., 40.), (30, 75., 40.)]);
    for reading in &mut cpu.readings {
        reading.gpu = None;
    }
    maps(vec![("A", vec![gpu]), ("Z", vec![cpu])])
}

#[test]
fn a_gpu_reading_counts_when_loads_have_the_same_timestamp() {
    for preset in presets_for(&gpu_and_cpu_only_loads()) {
        assert!(preset.expected[0].gpu.is_some(), "same-second GPU reading counts");
        assert_eq!(profile(&preset.config, 2).sensor, "GPU Avg");
    }
}

#[test]
fn older_gpu_readings_are_ignored_when_the_gpu_is_gone() {
    let mut maps = gpu_and_cpu_only_loads();
    let mut newest = maps.get("Z").unwrap().clone();
    newest.unix_s += 1;
    maps.set(newest);
    for preset in presets_for(&maps) {
        assert!(preset.expected.iter().all(|expected| expected.gpu.is_none()));
        assert!(!preset.notes.join("\n").contains("GPU"));
        assert_eq!(curve_at(&preset.config, 2, 54.), 30.0);
    }
    let mut config = Config::generic_for(BOARD);
    config.channels[2].profile = Some("Case".into());
    for preset in generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap() {
        assert!(!preset.config.reads_source(SOURCE_GPU_CORE));
    }
}

#[test]
fn notes_use_the_duty_of_the_reading_they_quote() {
    let maps = maps(vec![
        ("A", vec![group("Case", &[2], &[(100, 70., 65.), (60, 70.8, 65.1)])]),
        ("B", vec![group("Case", &[2], &[(100, 70., 65.), (30, 70.2, 66.2)])]),
    ]);
    for preset in presets_for(&maps) {
        let notes = preset.notes.join("\n");
        assert!(notes.contains("1.2 °C hotter at 30%"), "{notes}");
        assert!(!notes.contains("more than"), "{notes}");
    }
}

#[test]
fn a_cpu_fans_note_only_quotes_the_temperature_it_follows() {
    let maps = maps(vec![("Both", vec![group("CPU", &[0], &[(100, 70., 65.), (30, 71., 67.)])])]);
    for preset in presets_for(&maps) {
        let notes = preset.notes.join("\n");
        assert!(notes.contains("the CPU was 1.0 °C hotter at 30%"), "{notes}");
        assert!(!notes.contains("GPU"), "{notes}");
    }
}

#[test]
fn a_cool_load_does_not_prompt_a_claim_about_stopping() {
    let mut config = Config::example();
    config.channels[2].min_duty = 20;
    let mut calibrations = Calibrations::new(BOARD);
    calibrations.set(fan(2, 25, true));
    let maps = maps(vec![("Light load", vec![group("Case", &[2], &[(100, 44., 36.), (25, 45., 36.)])])]);
    let presets = generate(BOARD, &config, &calibrations, &maps).unwrap();
    assert!(!presets[0].notes.iter().any(|note| note.contains("could stop")));
}

#[test]
fn an_obsolete_group_has_no_prediction_or_unchanged_note_if_replaced() {
    let mut config = Config::example();
    config.fan_layout.push(FanGroup { name: Some("Case".into()), members: vec![2, 3, 4], profile: Some("Case".into()), color: None });
    for channel in &mut config.channels[2..=4] {
        channel.profile = None;
    }
    let readings = [(100, 70., 65.), (30, 78., 74.)];
    let maps = maps(vec![
        ("Old", vec![group("Case", &[2, 3], &readings)]),
        ("New", vec![group("Case", &[2, 3, 4], &readings)]),
    ]);
    for preset in generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap() {
        assert_eq!(preset.expected.iter().map(|entry| entry.load.as_str()).collect::<Vec<_>>(), ["New"]);
        assert!(!preset.notes.iter().any(|note| note.contains("keeps its profile")));
    }
}

#[test]
fn a_group_without_readings_cannot_claim_a_header() {
    let maps = maps(vec![("Render", vec![
        group("Empty", &[2], &[]),
        group("Case", &[2, 3], &[(100, 70., 65.), (30, 78., 74.)]),
    ])]);
    for preset in presets_for(&maps) {
        assert_eq!(profile(&preset.config, 2), profile(&preset.config, 3));
        assert!(!preset.notes.iter().any(|note| note.starts_with("Empty")));
    }
}

#[test]
fn grouped_fans_use_the_same_stop_threshold() {
    let mut config = Config::example();
    config.channels[2].min_duty = 0;
    config.channels[3].min_duty = 0;
    let mut calibrations = Calibrations::new(BOARD);
    calibrations.set(fan(2, 25, true));
    calibrations.set(fan(3, 35, true));
    let maps = maps(vec![("Render", vec![group("Case", &[2, 3], &[(100, 75., 40.), (35, 80., 40.)])])]);
    let presets = generate(BOARD, &config, &calibrations, &maps).unwrap();
    for index in [2, 3] {
        assert_eq!(channel(&presets[0].config, index).unwrap().stop_duty, 35);
    }
}

#[test]
fn a_two_sensor_curve_is_at_full_speed_by_the_gpu_target() {
    let mut maps = maps(vec![("GPU load", vec![group("Case", &[2], &[(100, 50., 73.), (30, 50., 81.)])])]);
    maps.set(LoadMap { load: "CPU load".into(), unix_s: 1, limit_c: 100., groups: vec![
        group("Case", &[2], &[(100, 90., 42.), (70, 92., 42.), (30, 96., 42.)]),
    ] });
    for preset in presets_for(&maps) {
        assert_eq!(profile(&preset.config, 2).sensor, "Case Temp");
        assert!(profile(&preset.config, 2).speed_profile.last().unwrap().0 <= preset.style.aim().full_c[1]);
    }
}

#[test]
fn pumps_follow_averages() {
    let maps = maps(vec![("Render", vec![group("Pump", &[1], &[(100, 70., 40.), (60, 76., 40.)])])]);
    for preset in presets_for(&maps) {
        assert_eq!(profile(&preset.config, 1).sensor, "CPU Avg");
    }
}

#[test]
fn replacing_a_composed_profile_removes_only_its_unused_inputs() {
    let mut config = Config::example();
    config.profiles.push(Profile { name: "Helper".into(), ..config.profiles[0].clone() });
    let composed = |name: &str, curve| Profile {
        name: name.into(), curve, sensor: String::new(), speed_profile: Vec::new(), function: Function::default(),
    };
    config.profiles.push(composed("Mix", Curve::Mix {
        first: "Helper".into(), second: "CPU".into(), operation: crate::config::Operation::Max, extra: Vec::new(),
    }));
    config.profiles.push(composed("Sync", Curve::Sync { source: "Mix".into(), offset: 0, proportional: false }));
    config.channels[2].profile = Some("Sync".into());
    config.validate_for_board(Some(BOARD)).unwrap();
    let maps = maps(vec![("Render", vec![group("Case", &[2], &[(100, 75., 40.), (30, 80., 40.)])])]);
    for preset in generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap() {
        assert!(preset.config.profiles.iter().all(|p| !["Mix", "Sync", "Helper"].contains(&p.name.as_str())));
        assert_eq!(profile(&preset.config, 0), profile(&config, 0));
    }
}

#[test]
fn exceeding_a_configuration_limit_names_the_resource() {
    let mut config = Config::example();
    let mut cpu_only = group("Case", &[2], &[(100, 75., 40.), (30, 80., 40.)]);
    for reading in &mut cpu_only.readings {
        reading.gpu = None;
    }
    let maps = maps(vec![("Render", vec![cpu_only])]);
    let error = |config: &Config| {
        config.validate_for_board(Some(BOARD)).unwrap();
        generate(BOARD, config, &Calibrations::new(BOARD), &maps).unwrap_err()
    };
    let mut crowded = config.clone();
    for i in crowded.profiles.len()..128 {
        crowded.profiles.push(Profile { name: format!("Saved {i}"), ..config.profiles[0].clone() });
    }
    assert!(error(&crowded).contains("need 129 profiles"));

    config.sensors[0].kind = SensorKind::TimeAverage { source: SOURCE_CPU_PACKAGE.into(), time_window_seconds: 21 };
    for i in config.sensors.len()..128 {
        config.sensors.push(CustomSensor { name: format!("Saved {i}"), kind: config.sensors[0].kind.clone() });
    }
    assert!(error(&config).contains("need 129 sensors"));
}

#[test]
fn cpu_and_pump_floors_cover_both_boards_and_dual_purpose_headers() {
    for board in crate::board::BOARDS {
        for case_fan in [false, true] {
            let mut config = Config::generic_for(board);
            let mut calibrations = Calibrations::new(board);
            let mut maps = Maps::new(board);
            let mut groups = Vec::new();
            for channel in &mut config.channels {
                let header = board.headers[usize::from(channel.index)];
                if header.role == HeaderRole::System { continue; }
                channel.case_fan = header.role == HeaderRole::FanOrPump && case_fan;
                channel.min_duty = header.configured(Some(channel)).min_duty();
                if channel.case_fan { channel.profile = Some("Case".into()); }
                calibrations.set(Fan { header: header.name.into(), ..fan(channel.index, 25, true) });
                groups.push(group(header.name, &[channel.index], &[(100, 70., 40.), (50, 77., 40.)]));
            }
            maps.set(LoadMap { load: "Render".into(), unix_s: 1, limit_c: 90., groups });
            for (measured, calibration) in [(false, Calibrations::new(board)), (true, calibrations)] {
                for preset in generate(board, &config, &calibration, &maps).unwrap() {
                    preset.config.validate_for_board(Some(board)).unwrap();
                    for entry in &maps.loads()[0].groups {
                        let index = entry.headers[0];
                        let channel = channel(&preset.config, index).unwrap();
                        let (role, _) = role(board, &config, index).unwrap();
                        if role == Role::Case && measured && preset.style == Style::Silent {
                            assert_eq!(channel.stop_duty, 25);
                        } else {
                            assert_eq!(channel.stop_duty, 0);
                            let floor = match (role, measured) {
                                (Role::Pump, true) => 50,
                                (Role::Pump, false) => 60,
                                (_, true) => 25,
                                (_, false) => 30,
                            };
                            assert!(channel.min_duty >= floor);
                            assert!(profile(&preset.config, index).speed_profile[0].1 >= floor);
                        }
                    }
                }
            }
        }
    }
}

/// xorshift: the same cases on every run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * (self.next() % 10_001) as f32 / 10_000.0
    }
    fn whole(&mut self, low: u8, high: u8) -> u8 {
        low + (self.next() % u64::from(high - low + 1)) as u8
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

#[test]
fn no_noisy_map_makes_an_unsafe_configuration() {
    const LOADS: [&str; 4] = ["CPU load", "GPU load", "Combined", "Rust build"];
    for seed in 1..=400_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut config = Config::example();
        config.poll_interval_ms = [500, 1000, 2000, 5000][usize::from(dice.whole(0, 3))];
        let paired = dice.chance(30);
        if paired {
            config.fan_layout.push(FanGroup { name: Some("Chassis".into()), members: vec![2, 3], profile: Some("Case".into()), color: Some("#336699".into()) });
            config.channels[2].profile = None;
            config.channels[3].profile = None;
        }
        if dice.chance(50) {
            for channel in config.channels.iter_mut().filter(|channel| channel.index != 1) {
                channel.min_duty = 0;
            }
        }
        let mut calibrations = Calibrations::new(BOARD);
        for index in 0..5 {
            if dice.chance(60) {
                calibrations.set(fan(index, dice.whole(1, 60), dice.chance(60)));
            }
        }
        let groups: Vec<Vec<u8>> = if paired { vec![vec![0], vec![1], vec![2, 3], vec![4]] } else { (0..5).map(|index| vec![index]).collect() };
        let has_gpu = dice.chance(80);
        let mut maps = Maps::new(BOARD);
        for load in LOADS.into_iter().take(usize::from(dice.whole(1, 4))) {
            let (cpu, gpu) = (dice.within(35.0, 99.0), dice.within(30.0, 92.0));
            let limit_c = dice.within(80.0, 95.0);
            let groups = groups.iter().map(|headers| {
                let (cpu_power, gpu_power) = (dice.within(0.0, 30.0) * dice.within(0.0, 1.0), dice.within(0.0, 30.0) * dice.within(0.0, 1.0));
                let floor = if headers.contains(&1) { 50 } else { dice.whole(5, 45) };
                let mut readings = Vec::new();
                let mut limited = false;
                for step in 0..=4_u8 {
                    let duty = REFERENCE - (REFERENCE - floor) / 4 * step;
                    let slow = (1.0 - f32::from(duty) / 100.0).powf(1.5);
                    let read = |base: f32, power: f32, dice: &mut Dice| base + power * slow + dice.within(-0.9, 0.9);
                    let (cpu, gpu) = (read(cpu, cpu_power, &mut dice), read(gpu, gpu_power, &mut dice));
                    limited = cpu >= limit_c || (has_gpu && gpu >= limit_c);
                    // A step that jumps over the limit leaves no reading, one that settles there does.
                    if step == 0 || !limited || dice.chance(50) {
                        readings.push(reading(duty, cpu, has_gpu.then_some(gpu)));
                    }
                    if limited {
                        break;
                    }
                }
                GroupMap { name: format!("Group {}", headers[0]), headers: headers.clone(), readings, limited }
            }).collect();
            maps.set(LoadMap { load: load.into(), unix_s: 1, limit_c, groups });
        }
        let presets = generate(BOARD, &config, &calibrations, &maps).unwrap_or_else(|why| panic!("seed {seed}: {why}"));
        check(&config, &calibrations, &maps, &presets);
        for pair in presets.windows(2) {
            for (quiet, fast) in pair[0].expected.iter().zip(&pair[1].expected) {
                assert!(quiet.duty <= fast.duty, "seed {seed}: {quiet:?} above {fast:?}");
            }
            for index in 0..5 {
                let quiet = profile(&pair[0].config, index);
                let fast = profile(&pair[1].config, index);
                assert_eq!(quiet.sensor, fast.sensor);
                for &(temp, _) in quiet.speed_profile.iter().chain(&fast.speed_profile) {
                    assert!(curve_at(&pair[0].config, index, temp) <= curve_at(&pair[1].config, index, temp) + 0.001,
                        "seed {seed}, header {index}, temperature {temp}");
                }
            }
        }
    }
}

#[test]
fn several_fans_that_each_help_a_little_are_not_all_left_slow() {
    // Four case fans, each worth 2.5 °C: together they are worth 10 °C.
    let mut config = Config::example();
    config.channels[5].profile = Some("Case".into());
    for with_gpu in [false, true] {
        let case = |index: u8| {
            let mut group = group("Case", &[index], &[(100, 84., 40.), (65, 85.2, 40.), (30, 86.5, 40.)]);
            if !with_gpu {
                group.readings.iter_mut().for_each(|reading| reading.gpu = None);
            }
            group
        };
        let maps = maps(vec![("Render", [2, 3, 4, 5].map(case).to_vec())]);
        let presets = generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap();
        check(&config, &Calibrations::new(BOARD), &maps, &presets);
        let [silent, balanced, cool] = [0, 1, 2].map(|style| &presets[style].expected[0]);
        // Curves that also follow a GPU are at full duty by its lower target.
        let most = if with_gpu { 88.0 } else { 75.0 };
        assert!(silent.duty <= most && silent.cpu <= 89.0, "GPU {with_gpu}: {silent:?}");
        assert!(silent.duty <= balanced.duty && balanced.duty <= cool.duty, "GPU {with_gpu}: {balanced:?} and {cool:?}");
        assert!(cool.cpu <= 86.0, "GPU {with_gpu}: {cool:?}");
    }
}

#[test]
fn a_fan_that_changes_nothing_stays_slow_however_hot_the_load_was() {
    for hot in [75.0_f32, 80.0, 86.0, 90.0, 94.0] {
        let useless = group("Case", &[2], &[(100, hot, 60.), (65, hot, 60.), (30, hot, 60.)]);
        let maps = maps(vec![("Render", vec![useless])]);
        for preset in generate(BOARD, &Config::example(), &Calibrations::new(BOARD), &maps).unwrap() {
            let duty = curve_at(&preset.config, 2, 70.0);
            assert!(duty <= 30.0, "{:?} runs at {duty}% at 70 °C after a load at {hot} °C", preset.style);
        }
    }
}

#[test]
fn small_cpu_rises_count_even_when_case_fans_help_the_gpu_more() {
    let mut config = Config::example();
    config.channels[5].profile = Some("Case".into());
    let case = |readings: &[(u8, f32, f32)]| [2, 3, 4, 5].map(|index| group("Case", &[index], readings)).to_vec();
    let maps = maps(vec![
        ("Render", case(&[(100, 84., 60.), (65, 85.2, 60.), (30, 86.5, 60.)])),
        ("GPU load", case(&[(100, 48., 67.), (65, 48., 68.), (30, 48., 78.)])),
    ]);
    let presets = generate(BOARD, &config, &Calibrations::new(BOARD), &maps).unwrap();
    check(&config, &Calibrations::new(BOARD), &maps, &presets);
    for preset in &presets {
        let config = &preset.config;
        assert_eq!(profile(config, 2).sensor, "Case Temp");
        assert_eq!(curve_at(config, 2, 45.), 30.0);
    }
}

#[test]
fn a_load_beyond_the_end_of_a_curve_does_not_speed_up_a_cooler_one() {
    // The curve follows the hotter of both and ends at 88 °C, below the CPU load.
    let mut maps = maps(vec![
        ("CPU render", vec![group("Case", &[2], &[(100, 89., 40.), (70, 92.5, 40.), (30, 94.5, 40.)])]),
        ("GPU render", vec![group("Case", &[2], &[(100, 50., 81.), (40, 50., 85.), (30, 50., 86.)])]),
    ]);
    for mut load in maps.loads().to_vec() {
        load.limit_c = 95.0;
        maps.set(load);
    }
    let presets = generate(BOARD, &Config::example(), &Calibrations::new(BOARD), &maps).unwrap();
    check(&Config::example(), &Calibrations::new(BOARD), &maps, &presets);
    let duty = curve_at(&presets[0].config, 2, 85.0);
    assert!(duty <= 45.0, "{duty}% at 85 °C, where 40% was enough");
}

#[test]
fn the_note_points_to_measure_on_start_stop() {
    let maps = maps(vec![("Render", vec![group("Case", &[2], &[(100, 70., 40.), (30, 73., 40.)])])]);
    let presets = generate(BOARD, &Config::example(), &Calibrations::new(BOARD), &maps).unwrap();
    assert!(presets[0].notes.iter().any(|note| note.contains("At least one of these fans was not measured in Fans → Start / Stop → Measure.")));
}
