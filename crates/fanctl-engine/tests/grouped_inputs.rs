//! Integration of physical header limits with a shared, mixed-source demand.
use fanctl_core::{
    board::BOARDS,
    config::{Config, Curve, CustomSensor, FanGroup, MixFunction, SensorKind},
};
use fanctl_engine::{Engine, Inputs};

#[test]
fn grouped_flat_curve_requires_fan_confirmation_and_fails_safe_on_either_missing_input() {
    let board = BOARDS
        .iter()
        .find(|b| b.product == "B650 GAMING X AX V2")
        .unwrap();
    let mut cfg = Config::generic_for(board);
    for (name, kind) in [
        ("Board", SensorKind::BoardTemperature { input: 5 }),
        ("External", SensorKind::File { slot: 1 }),
        (
            "Hotter",
            SensorKind::Mix {
                mix_function: MixFunction::Max,
                sources: vec!["Board".into(), "External".into()],
            },
        ),
    ] {
        cfg.sensors.push(CustomSensor {
            name: name.into(),
            kind,
        });
    }
    let mut curve = cfg.profiles[0].clone();
    curve.name = "Shared cooling".into();
    curve.sensor = "Hotter".into();
    curve.function = Default::default();
    curve.curve = Curve::Flat;
    curve.speed_profile = vec![(20., 25)];
    cfg.fan_layout.push(FanGroup {
        name: Some("Intake".into()),
        members: vec![1, 3],
        profile: Some(curve.name.clone()),
        color: None,
    });
    cfg.profiles.push(curve);
    cfg.channels[3].profile = None;
    cfg.channels[3].min_duty = 50;
    assert!(
        cfg.validate_for_board(Some(board))
            .unwrap_err()
            .iter()
            .any(|e| e.contains("Keep pump headers independent"))
    );
    cfg.channels[3].case_fan = true;
    let cfg = Config::from_toml_for_board(&cfg.to_toml(), Some(board)).unwrap();
    for (board_temp, file_temp, expected) in [
        (Some(35), Some(40.), (25, 50)),
        (None, Some(40.), (100, 100)),
        (Some(35), None, (100, 100)),
    ] {
        let mut engine = Engine::with_headers(&cfg, Some(board.headers));
        let mut files = [None; 16];
        files[0] = file_temp;
        engine.set_files(files);
        let inputs = Inputs {
            cpu_package: Some(45.),
            gpu_core: None,
        };
        let out = engine.tick_with_board(1., &inputs, &[None, None, board_temp]);
        assert_eq!(out.channels[1].applied_duty, Some(expected.0));
        assert_eq!(out.channels[3].applied_duty, Some(expected.1));
        assert!(!out.channels[2].controlled);
    }
}
