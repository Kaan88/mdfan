use super::*;
use crate::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
use crate::config::{FanGroup, PUMP_MIN_DUTY, TraySensor};
use crate::cooling_map::{LoadMap, Reading};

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
        index, header: BOARD.headers[usize::from(index)].name.into(), max_rpm: 1500, min_duty, min_rpm: 500, stops,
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
    Shape { points: profile(config, index).speed_profile.clone(), stop: 0, last: None }.duty_at(temp)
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
                assert!(style == Style::Silent && kind == Role::Case && known.stops && before.min_duty == 0, "{what}");
                assert!(after.stop_duty == known.min_duty && after.start_duty >= known.start_duty.unwrap(), "{what}");
                let start = points.iter().find(|point| point.1 >= known.min_duty).unwrap().0;
                assert!((LOWEST_START_C..=START_C).contains(&start), "starts at {start}. {what}");
            } else {
                let least = known.map_or(0, |known| known.min_duty).max(minimum).max(before.min_duty);
                assert!(points[0].1 >= least && after.min_duty >= least, "below {least}%. {what}");
                assert!(kind != Role::Pump || after.min_duty >= PUMP_MIN_DUTY, "{what}");
                assert!(kind != Role::Cpu || after.min_duty >= CPU_FAN_DUTY, "{what}");
            }
            // A load too hot for any lower duty gets every fan at full duty.
            for group in maps.loads().iter().flat_map(|map| &map.groups).filter(|group| group.headers.contains(&index)) {
                if group.limited && group.readings.len() == 1 {
                    let temp = sensed(new, &profile(new, index).sensor, group.readings[0].cpu, group.readings[0].gpu);
                    assert_eq!(curve_at(new, index, temp), 100.0, "too little at {temp}. {what}");
                }
            }
        }
        assert_eq!(preset.expected.iter().map(|expected| expected.load.as_str()).collect::<Vec<_>>(),
            maps.loads().iter().map(|map| map.load.as_str()).collect::<Vec<_>>());
        for (expected, map) in preset.expected.iter().zip(maps.loads()) {
            let hottest = |value: &dyn Fn(&Reading) -> Option<f32>| {
                map.groups.iter().filter_map(|group| value(&group.readings[0])).fold(f32::NEG_INFINITY, f32::max)
            };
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
        assert_eq!(sensors, [SOURCE_CPU_PACKAGE, SOURCE_CPU_PACKAGE, "GPU Avg", "Case Temp"]);
        assert_eq!(new.sensors, config.sensors, "the ones it needs are there already");
        // Header 3 was not mapped and keeps the profile the others had.
        assert_eq!(new.profile_for(&new.channels[3]), config.profile_for(&config.channels[3]));
        let names: Vec<&str> = new.profiles.iter().map(|profile| profile.name.as_str()).collect();
        assert_eq!(names, ["Case", &config.channels[0].name, &config.channels[1].name, &config.channels[2].name, &config.channels[4].name]);
        assert_eq!(preset.notes.len(), 4, "{:?}", preset.notes);
    }
    // Cooler and faster from style to style, by enough to notice between the ends.
    for load in 0..2 {
        let of = |preset: usize| &presets[preset].expected[load];
        for (quiet, fast) in [(0, 1), (1, 2)] {
            assert!(of(quiet).duty <= of(fast).duty && of(quiet).cpu >= of(fast).cpu && of(quiet).gpu >= of(fast).gpu,
                "{:?} and {:?}", of(quiet), of(fast));
        }
        assert!(of(2).duty - of(0).duty >= 10.0, "{:?} and {:?}", of(0), of(2));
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
                assert!(preset.notes[0].contains("even with every fan at full speed"), "{}", preset.notes[0]);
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

    // A minimum the user set is kept, and the note says what it costs.
    config.channels[2].min_duty = 35;
    let presets = generate(BOARD, &config, &calibrations, &maps).unwrap();
    check(&config, &calibrations, &maps, &presets);
    assert_eq!(stops(&presets[0]), [0; 4]);
    assert!(presets[0].notes.iter().any(|note| note.contains("if its minimum duty were 0%")), "{:?}", presets[0].notes);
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
        assert!(notes.iter().any(|note| note.contains("only a lower bound")), "{notes:?} {expected:?}");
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
    for (one, other) in of(&maps).iter().zip(&of(&turned)) {
        for index in [0, 1, 2, 4] {
            assert_eq!(profile(&one.config, index), profile(&other.config, index), "{:?}", one.style);
        }
        assert_eq!(one.notes.iter().collect::<BTreeSet<_>>(), other.notes.iter().collect::<BTreeSet<_>>());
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
        println!("seed {seed}");
        check(&config, &calibrations, &maps, &presets);
    }
}
