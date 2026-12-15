// Numerical checks against CoolerControl 0d73fb9 (engine/commanders/mix.rs),
// Fan Control's public docs, and our recorded V288 virtual-control outputs.
use super::*;

#[test]
fn folds_all_members_before_rounding_and_never_masks_loss() {
    let fold = |op, values: &[u8]| combine(op, values.iter().copied().map(Some)).unwrap();
    assert_eq!(fold(Operation::Average, &[20, 21]), 20);
    assert_eq!(fold(Operation::Average, &[0, 80, 100]), 60);
    assert_eq!(fold(Operation::Sum, &[85, 90, 100]), 100);
    assert_eq!(fold(Operation::Sum, &[2, 1, 4]), 7);
    assert_eq!(fold(Operation::Subtract, &[90, 10, 30]), 50);
    assert_eq!(fold(Operation::Subtract, &[10, 80, 90]), 0);
    for op in [
        Operation::Max,
        Operation::Min,
        Operation::Average,
        Operation::Sum,
        Operation::Subtract,
    ] {
        assert_eq!(combine(op, [Some(20), Some(80), None].into_iter()), None);
    }
}

#[test]
fn trigger_demands_a_sustained_crossing_in_seconds_and_preserves_state() {
    let mut cfg = typed(Curve::Trigger { response: 1, response_down: None }, &[(50., 30), (70., 80)]);
    cfg.poll_interval_ms = 500;
    let mut e = Engine::new(&cfg);
    let mut values = Vec::new();
    for (i, t) in [40., 70., 69., 70., 71., 70., 51., 50., 50., 50., 100., 60.]
        .into_iter()
        .enumerate()
    {
        if i == 4 {
            e.reconfigure(&cfg);
        }
        values.push(
            e.tick(
                i as f64 / 2.,
                &Inputs {
                    cpu_package: Some(t),
                    gpu_core: None,
                },
            )
            .channels[0]
                .applied_duty
                .unwrap(),
        );
    }
    assert_eq!(values, [30, 30, 30, 30, 30, 80, 80, 80, 80, 30, 100, 80]);
}

#[test]
fn auto_interpolates_at_idle_then_reacts_to_trend_and_limits() {
    let mut cfg = typed(
        Curve::Load {
            response: 1,
            step: 4,
            deadband: 5,
        },
        &[(50., 20), (75., 90)],
    );
    assert_eq!(
        series(&cfg, &[30., 60., 70., 71., 72., 73., 72., 71., 70., 80., 100.]),
        [20, 48, 76, 80, 84, 88, 88, 88, 86, 90, 100]
    );
    assert_eq!(
        series(&cfg, &[25., 75., 76., 77., 78., 79., 80.]),
        [20, 76, 80, 84, 88, 90, 90]
    );
    cfg.profiles[0].curve = Curve::Load {
        response: 1,
        step: 0,
        deadband: 5,
    };
    assert!(cfg.validate().is_err());
    cfg.profiles[0].curve = Curve::Load {
        response: 1,
        step: 1,
        deadband: 25,
    };
    assert!(cfg.validate().is_err());
}

#[test]
fn proportional_offsets_and_ordered_subtraction_do_not_mask_a_lost_input() {
    let mut cfg = typed(Curve::Linear, &[(0., 0), (99., 99)]);
    cfg.sensors = vec![
        CustomSensor {
            name: "Scaled".into(),
            kind: SensorKind::Offset {
                source: SOURCE_CPU_PACKAGE.into(),
                degrees: 25.,
                proportional: true,
            },
        },
        CustomSensor {
            name: "Net".into(),
            kind: SensorKind::Mix {
                mix_function: MixFunction::Subtract,
                sources: vec!["Scaled".into(), SOURCE_GPU_CORE.into()],
            },
        },
    ];
    cfg.profiles[0].sensor = "Net".into();
    let mut sync = cfg.profiles[0].clone();
    sync.name = "Copy".into();
    sync.sensor.clear();
    sync.speed_profile.clear();
    sync.curve = Curve::Sync {
        source: cfg.profiles[0].name.clone(),
        offset: -25,
        proportional: true,
    };
    cfg.channels[0].profile = Some(sync.name.clone());
    cfg.profiles.push(sync);
    cfg.validate().unwrap();
    let mut e = Engine::new(&cfg);
    let out = e.tick(
        0.,
        &Inputs {
            cpu_package: Some(64.),
            gpu_core: Some(20.),
        },
    );
    assert_eq!(sensor_value(out, "Scaled"), 80.);
    assert_eq!(sensor_value(out, "Net"), 60.);
    assert_eq!(out.channels[0].applied_duty, Some(45));
    assert_eq!(e.tick(10., &Inputs::default()).channels[0].applied_duty, Some(100));
}

#[test]
fn destination_rate_never_delays_a_failsafe() {
    let mut cfg = typed(Curve::Trigger { response: 0, response_down: None }, &[(50., 30), (70., 80)]);
    cfg.profiles[0].function = Function {
        step_size_min: 1,
        step_size_max: 8,
        step_size_min_decreasing: 1,
        step_size_max_decreasing: 3,
        ..Function::default()
    };
    cfg.validate().unwrap();
    assert_eq!(series(&cfg, &[40., 75., 40., 100., 40.]), [30, 38, 35, 100, 97]);
}

#[test]
fn replay_v288_virtual_controls() {
    let mut cfg = typed(Curve::Linear, &[(40., 20), (80., 100)]);
    cfg.profiles[0].function.kind = FunctionKind::Standard {
        deviance: Some(2.),
        deviance_decreasing: Some(2.),
        response_delay: Some(1),
        response_delay_decreasing: Some(1),
        only_downward: Some(false),
        ignore_hysteresis_at_limits: Some(true),
    };
    let trigger = typed(Curve::Trigger { response: 1, response_down: None }, &[(50., 30), (70., 80)]);
    let auto = typed(
        Curve::Load {
            step: 2,
            deadband: 3,
            response: 2,
        },
        &[(50., 20), (75., 100)],
    );
    let flat = typed(Curve::Flat, &[(0., 37)]);
    let mut mix = cfg.profiles[0].clone();
    mix.curve = Curve::Mix {
        first: "Linear".into(),
        second: "Trigger".into(),
        extra: vec![],
        operation: Operation::Max,
    };
    mix.function = Function::default();
    mix.speed_profile.clear();
    mix.sensor.clear();
    cfg.profiles.extend([
        flat.profiles[0].clone(),
        trigger.profiles[0].clone(),
        auto.profiles[0].clone(),
        mix,
    ]);
    let mut legacy = auto.profiles[0].clone();
    legacy.curve = Curve::Auto;
    cfg.profiles.push(legacy);
    let mut baseline = auto.profiles[0].clone();
    baseline.curve = Curve::Load { step: 2, deadband: 3, response: 1 };
    cfg.profiles.push(baseline);
    let names = ["Linear", "Flat", "Trigger", "Auto", "Mix", "Legacy on same points", "Auto (1s baseline)"];
    cfg.channels.clear();
    for (i, p) in cfg.profiles.iter_mut().enumerate() {
        p.name = names[i].into();
        cfg.channels.push(Channel {
            index: i as u8,
            name: names[i].into(),
            profile: Some(p.name.clone()),
            min_duty: 0,
            tach: false,
        });
    }
    cfg.validate().unwrap();
    let mut e = Engine::new(&cfg);
    let mut errors: [Vec<f32>; 7] = Default::default();
    for line in include_str!("../../../docs/data/fancontrol-types-trace.csv")
        .lines()
        .skip(1)
    {
        let cols: Vec<_> = line.split(',').collect();
        let temp = cols[2].parse().ok();
        let out = e.tick(
            cols[1].parse().unwrap(),
            &Inputs {
                cpu_package: temp,
                gpu_core: None,
            },
        );
        for (i, column) in [6, 8, 10, 12, 14, 12, 12].into_iter().enumerate() {
            if let Ok(recorded) = cols[column].parse::<f32>() {
                let applied = out.channels[i].applied_duty.unwrap();
                errors[i].push((f32::from(applied) - recorded).abs());
            }
        }
    }
    for (i, samples) in errors.iter_mut().enumerate() {
        samples.sort_by(f32::total_cmp);
        let within = samples.iter().filter(|&&err| err <= 5.).count();
        println!(
            "{}: within 5 pts {within}/{}; median {:.2}; worst {:.2}",
            names[i],
            samples.len(),
            samples[samples.len() / 2],
            samples.last().unwrap()
        );
        assert!(samples.len() > 1600);
        if i != 5 {
            assert!(samples[samples.len() / 2] <= 5.);
            assert!(within >= [1625, 1672, 1643, 1351, 1648, 0, 1356][i], "{}", names[i]);
        }
        if i == 1 {
            // Flat is sensor-independent in Fan Control. mdfan deliberately requests 100
            // instead of 37 during the dropout and the first recovery sample.
            assert_eq!(samples.iter().filter(|&&err| err == 63.).count(), 21);
            assert_eq!(within, samples.len() - 21);
        }
    }
}

#[test]
fn trigger_applies_separate_rise_and_fall_delays() {
    let cfg = typed(Curve::Trigger { response: 0, response_down: Some(2) }, &[(50., 30), (70., 80)]);
    assert_eq!(series(&cfg, &[40., 71., 49., 49., 49.]), [30, 80, 80, 80, 30]);
}
