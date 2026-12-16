use super::*;
use crate::board::{HeaderRole, MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD};

const EXAMPLE: &[u8] = br#"{
  "FutureRootKey": true,
  "Sensors": {"HardwareOptions": {}},
  "FanControl": {
    "FutureSection": {},
    "Sensors": [
      {"Identifier":"/intelcpu/0/temperature/22","NickName":"CPU Package"},
      {"Identifier":"/gpu-nvidia/0/temperature/0","NickName":"GPU Core"},
      {"Identifier":"/lpc/nct6687d/temperature/4","NickName":"Board Temp"}
    ],
    "CustomSensors": [
      {"NickName":"Combined","Identifier":"Mix/Combined","AllowMissingSensor":true,
       "SelectedMixFunction":1,"SelectedSensors":[{"Identifier":"Time/Smoothed"},{"Identifier":"/gpu-nvidia/0/temperature/0"}]},
      {"NickName":"Smoothed","Identifier":"Time/Smoothed","SelectedTime":17,
       "SelectedTempSource":{"Identifier":"/intelcpu/0/temperature/22"}},
      {"NickName":"Average","Identifier":"Mix/Average","SelectedMixFunction":0,
       "SelectedSensors":[{"Identifier":"/gpu-nvidia/0/temperature/0"}]},
      {"NickName":"Minimum","Identifier":"Mix/Minimum","SelectedMixFunction":2,
       "SelectedSensors":[{"Identifier":"/gpu-nvidia/0/temperature/0"}]},
      {"NickName":"Total","Identifier":"Mix/Total","SelectedMixFunction":3,
       "SelectedSensors":[{"Identifier":"/gpu-nvidia/0/temperature/0"}]},
      {"NickName":"Difference","Identifier":"Mix/Difference","SelectedMixFunction":4,
       "SelectedSensors":[{"Identifier":"/gpu-nvidia/0/temperature/0"}]},
      {"NickName":"File","Identifier":"File/External","FileFullName":"fixture.txt"},
      {"NickName":"Offset","Identifier":"Offset/Temp","Offset":12,"SelectedTempSource":{"Identifier":"/gpu-nvidia/0/temperature/0"}},
      {"NickName":"Board Mix","Identifier":"Mix/Board","SelectedMixFunction":1,
       "SelectedSensors":[{"Identifier":"/lpc/nct6687d/temperature/4"},{"Identifier":"/gpu-nvidia/0/temperature/0"}]}
    ],
    "FanCurves": [
      {"Name":"CPU Duty","CommandMode":0,"Points":["81,100","37.5,32","59,46"],
       "SelectedTempSource":{"Identifier":"Mix/Combined"},"FutureCurveOption":[1,2],
       "HysteresisConfig":{"HysteresisValueUp":1.5,"HysteresisValueDown":3.5,"ResponseTimeUp":2,
         "ResponseTimeDown":6,"OnlyDownward":true,"IgnoreHysteresisAtLimits":false}},
      {"Name":"Slope","MinimumTemperature":34,"MaximumTemperature":77,"MinimumFanSpeed":21,"MaximumFanSpeed":100,
       "SelectedTempSource":{"Identifier":"/gpu-nvidia/0/temperature/0"}},
      {"Name":"Follow","SelectedControl":{"Identifier":"/lpc/nct6687d/control/0"}},
      {"Name":"Always","Percent":56},
      {"Name":"Combined duty","SelectedFanCurves":[{"Name":"Slope"},{"Name":"CPU Duty"}],"SelectedMixFunction":0},
      {"Name":"Board Duty","Points":["25,20","56,90"],"SelectedTempSource":{"Identifier":"Mix/Board"}},
      {"Name":"Trigger","IdleFanSpeed":25,"LoadFanSpeed":95,"IdleTemperature":45,"LoadTemperature":70,
       "SelectedTempSource":{"Identifier":"/lpc/nct6687d/temperature/4"}},
      {"Name":"RPM","CommandMode":1,"Percent":1200}
    ],
    "Controls": [
      {"NickName":"Front","Identifier":"/lpc/nct6687d/control/3","Enable":true,"SelectedFanCurve":{"Name":"Follow"},
       "SelectedCommandStepUp":17,"SelectedCommandStepDown":12,"MinimumPercent":31},
      {"NickName":"CPU fan","Identifier":"/lpc/nct6687d/control/0","Enable":true,"SelectedFanCurve":{"Name":"CPU Duty"},
       "SelectedCommandStepUp":11,"SelectedCommandStepDown":9,"SelectedStart":43,"SelectedStop":16,"MinimumPercent":28},
      {"NickName":"Pump","Identifier":"/lpc/nct6687d/control/1","Enable":true,"SelectedFanCurve":{"Name":"Always"},
       "SelectedCommandStepUp":19,"SelectedCommandStepDown":18,"MinimumPercent":30},
      {"NickName":"Rear","Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"Slope"}},
      {"NickName":"Top","Identifier":"/lpc/nct6687d/control/4","Enable":true,"SelectedFanCurve":{"Name":"CPU Duty"},
       "SelectedCommandStepUp":15,"SelectedCommandStepDown":7},
      {"NickName":"Spare","Identifier":"/lpc/nct6687d/control/5","Enable":false,"SelectedFanCurve":{"Name":"Always"}},
      {"NickName":"Side","Identifier":"/lpc/nct6687d/control/6","Enable":true,"SelectedFanCurve":{"Name":"Board Duty"}},
      {"NickName":"Bottom","Identifier":"/lpc/nct6687d/control/7","SelectedFanCurve":{"Name":"Always"}},
      {"NickName":"GPU fan","Identifier":"/gpu-nvidia/0/control/0","Enable":true,"SelectedFanCurve":{"Name":"Slope"}}
    ]
  }
}"#;

fn noted(notes: &[Note], name: &str, detail: &str) -> bool {
    notes
        .iter()
        .any(|note| note.name == name && note.detail.contains(detail))
}

#[test]
fn a_follower_keeps_the_rounded_up_floor_and_rejects_ambiguous_offsets() {
    let json = std::str::from_utf8(EXAMPLE).unwrap().replace("\"MinimumPercent\":28", "\"MinimumPercent\":70.2");
    let imported = from_json(json.as_bytes(), Some(TEST_BOARD)).unwrap();
    assert_eq!(imported.config.channels[3].min_duty, 71);
    for flag in ["\"Proportional\":true", "\"SelectedOffset\":101"] {
        let json = json.replace("\"Name\":\"Follow\",", &format!("\"Name\":\"Follow\",{flag},"));
        let imported = from_json(json.as_bytes(), Some(TEST_BOARD)).unwrap();
        assert!(imported.config.channels[3].profile.is_none());
    }
}

#[test]
fn imports_curves_channels_and_shared_followers() {
    let Import { config, notes } = from_json(EXAMPLE, Some(TEST_BOARD)).unwrap();
    let channels = &config.channels;
    assert_eq!(
        channels.iter().map(|c| c.index).collect::<Vec<_>>(),
        (0..8).collect::<Vec<_>>()
    );
    assert_eq!(channels[0].name, TEST_BOARD.headers[0].name);
    assert_eq!(channels[0].min_duty, 28);
    assert_eq!((channels[0].start_duty, channels[0].stop_duty), (43, 16));
    assert!(channels[1].profile.is_none());
    assert!(channels.iter().all(|channel| channel.tach));
    assert_eq!(channels[2].profile.as_deref(), Some("Slope"));
    assert_eq!(channels[3].min_duty, 31);
    assert_eq!(channels[3].profile, channels[0].profile);
    assert_ne!(channels[4].profile, channels[0].profile);
    assert!(channels[5..].iter().all(|c| c.profile.is_none()));

    let graph = &config.profiles[0];
    assert_eq!(graph.speed_profile, [(37.5, 32), (59.0, 46), (81.0, 100)]);
    assert_eq!(graph.sensor, "Combined");
    assert_eq!(
        (graph.function.step_size_max, graph.function.step_size_max_decreasing),
        (11, 9)
    );
    assert_eq!(
        graph.function.kind,
        FunctionKind::Standard {
            deviance: Some(1.5),
            deviance_decreasing: Some(3.5),
            response_delay: Some(2),
            response_delay_decreasing: Some(6),
            only_downward: Some(true),
            ignore_hysteresis_at_limits: Some(false),
        }
    );
    assert_eq!(config.profiles[1].speed_profile, [(34.0, 21), (77.0, 100)]);
    assert_eq!(config.profiles[2].speed_profile, [(0.0, 56)]);
    assert_eq!(config.profiles[2].sensor, SOURCE_CPU_PACKAGE);
    assert_eq!(config.profiles[1].curve, Kind::Linear);
    assert_eq!(config.profiles[2].curve, Kind::Flat);
    assert!(matches!(config.profiles[3].curve, Kind::Mix { operation: Operation::Max, .. }));
    assert_eq!(config.profiles[4].function.step_size_max, 15);
    assert_eq!(config.profiles[4].function.step_size_max_decreasing, 7);
    assert!(noted(&notes.carried_over, "Follow", "shares"));
    assert!(noted(
        &notes.carried_over,
        "CPU Duty",
        "Ignore hysteresis at limits = false"
    ));
    assert!(!noted(&notes.not_carried, "CPU Duty", "Ignore hysteresis at limits"));
    for (name, detail) in [
        ("Front", "Different step limits"),
        ("Pump", "pump floor"),
        ("Spare", "disabled"),
        ("Bottom", "disabled"),
        ("GPU fan", "does not refer to a motherboard header"),
        ("RPM", "RPM"),
        ("Side", "Board Duty"),
    ] {
        assert!(noted(&notes.not_carried, name, detail), "{name}: {detail}");
    }
}

#[test]
fn imports_argb_tray_colors_and_rejects_bad_or_duplicate_entries() {
    let bytes = br##"{"FanControl":{"FanCurves":[],"Controls":[]},
        "MainWindow":{"TrayIcons":[
            {"SensorId":{"Identifier":"/amdcpu/0/temperature/2"},"Color":"#FF123456"},
            {"SensorId":{"Identifier":"NVApiWrapper/0-Test/sensor/0"},"Color":"#00abcd"},
            {"SensorId":{"Identifier":"/amdcpu/0/temperature/2"},"Color":"#ffffff"},
            {"SensorId":{"Identifier":"NVApiWrapper/1-Test/sensor/0"},"Color":"#cccccc"}
        ]}}"##;
    let mut cfg = from_json(bytes, None).unwrap().config;
    assert_eq!(cfg.tray_sensors.len(), 2);
    assert_eq!(cfg.tray_sensors[0].source, SOURCE_CPU_PACKAGE);
    assert_eq!(cfg.tray_sensors[0].rgb(), Some(0x123456));
    assert_eq!(cfg.tray_sensors[1].source, SOURCE_GPU_CORE);
    assert_eq!(cfg.tray_sensors[1].rgb(), Some(0xabcd));
    cfg.tray_sensors[1].color = "#ff12zz".into();
    assert!(cfg.validate().is_err());
    cfg.tray_sensors[1] = cfg.tray_sensors[0].clone();
    assert!(cfg.validate().is_err());
}

#[test]
fn imports_sources_and_orders_custom_sensors_by_dependency() {
    let Import { config, notes } = from_json(EXAMPLE, Some(TEST_BOARD)).unwrap();
    let sensor = |name: &str| &config.sensors.iter().find(|s| s.name == name).unwrap().kind;
    assert_eq!(config.sensors[0].name, "Smoothed");
    assert_eq!(sensor("Offset"), &SensorKind::Offset { source: SOURCE_GPU_CORE.into(), degrees: 12., proportional: false });
    assert_eq!(
        sensor("Smoothed"),
        &SensorKind::TimeAverage {
            source: SOURCE_CPU_PACKAGE.into(),
            time_window_seconds: 17,
        }
    );
    assert_eq!(
        sensor("Combined"),
        &SensorKind::Mix {
            mix_function: MixFunction::Max,
            sources: vec!["Smoothed".into(), SOURCE_GPU_CORE.into()],
        }
    );
    for (name, mix_function) in [
        ("Average", MixFunction::Avg),
        ("Minimum", MixFunction::Min),
        ("Total", MixFunction::Sum),
        ("Difference", MixFunction::Subtract),
    ] {
        assert_eq!(
            sensor(name),
            &SensorKind::Mix {
                mix_function,
                sources: vec![SOURCE_GPU_CORE.into()]
            }
        );
    }
    assert!(noted(&notes.carried_over, "CPU Package", SOURCE_CPU_PACKAGE));
    assert!(noted(&notes.carried_over, "GPU Core", SOURCE_GPU_CORE));
    for (name, detail) in [
        ("File", "File custom sensor"),
        ("Board Temp", "Unsupported temperature source"),
        ("Board Mix", "Board Temp"),
        ("Trigger", "Board Temp"),
        ("Board Duty", "Board Mix"),
        ("Combined", "100 °C"),
    ] {
        assert!(noted(&notes.not_carried, name, detail), "{name}: {detail}");
    }
}

#[test]
fn accepts_bom_ignores_unknown_keys_and_round_trips_valid_config() {
    let bytes = [b"\xef\xbb\xbf", EXAMPLE].concat();
    let config = from_json(&bytes, Some(TEST_BOARD)).unwrap().config;
    config.validate_for_board(Some(TEST_BOARD)).unwrap();
    assert_eq!(
        Config::from_toml_for_board(&config.to_toml(), Some(TEST_BOARD)).unwrap(),
        config
    );
}

#[test]
fn saved_configs_parse_back_equal_and_serialize_unchanged() {
    let imported = from_json(EXAMPLE, Some(TEST_BOARD)).unwrap().config;
    for config in [Config::generic(), Config::example(), imported] {
        let text = config.to_toml();
        let back = Config::from_toml_for_board(&text, Some(TEST_BOARD)).unwrap();
        assert_eq!(back, config);
        assert_eq!(back.to_toml(), text);
    }
}

#[test]
fn gives_a_clear_error_for_malformed_or_unrecognised_files() {
    let malformed = from_json(b"{\n  \"FanControl\": [}", Some(TEST_BOARD)).unwrap_err();
    assert!(malformed.contains("Invalid Fan Control JSON"));
    assert!(malformed.contains("line 2"));
    assert!(from_json(b"{}", Some(TEST_BOARD)).unwrap_err().contains("FanControl"));
    assert!(from_json(&[0xff], Some(TEST_BOARD)).unwrap_err().contains("UTF-8"));
}

#[test]
fn leaves_ambiguous_or_cyclic_controls_on_bios() {
    let import = from_json(br#"{"FanControl":{
      "FanCurves":[{"Name":"First","SelectedControl":{"Identifier":"/lpc/nct6687d/control/3"}},
                   {"Name":"Second","SelectedControl":{"Identifier":"/lpc/nct6687d/control/2"}}],
      "Controls":[{"NickName":"Rear","Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"First"}},
                  {"NickName":"Front","Identifier":"/lpc/nct6687d/control/3","Enable":true,"SelectedFanCurve":{"Name":"Second"}},
                  {"NickName":"Top","Identifier":"/lpc/nct6687d/control/4","Enable":true},
                  {"NickName":"Spare","Identifier":"/lpc/nct6687d/control/4","Enable":true}]
    }}"#, Some(TEST_BOARD)).unwrap();
    assert!(import.config.channels.iter().all(|c| c.profile.is_none()));
    assert!(noted(&import.notes.not_carried, "Rear", "Follow cycle"));
    assert!(noted(&import.notes.not_carried, "Front", "Follow cycle"));
    assert!(noted(&import.notes.not_carried, "Top", "duplicate controls"));
    assert!(noted(&import.notes.not_carried, "Spare", "duplicate controls"));
}

#[test]
fn uses_the_selected_chip_header_order_and_pump_role() {
    const SYSTEM: Header = Header {
        name: "Chassis",
        role: HeaderRole::System,
        has_tach: true,
    };
    const HEADERS: &[Header] = &[
        Header {
            name: "Water pump",
            role: HeaderRole::Pump,
            has_tach: true,
        },
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        SYSTEM,
        Header {
            name: "Auxiliary",
            ..SYSTEM
        },
    ];
    let board = BoardDescription {
        name: "Test board",
        chip: "NCT6798D",
        headers: HEADERS,
        ..*TEST_BOARD
    };
    let json = br#"{"FanControl":{
      "FanCurves":[{"Name":"Constant","Percent":62,"IgnoreHysteresisAtLimits":true},
                   {"Name":"Follow","SelectedControl":{"Identifier":"/lpc/nct6687d/control/2"}}],
      "Controls":[
        {"NickName":"Pump name in export","Identifier":"/lpc/nct6798d/control/0","Enable":true,
         "SelectedFanCurve":{"Name":"Constant"},"MinimumPercent":49},
        {"NickName":"Case fan","Identifier":"/lpc/nct6798d/control/10","Enable":true,"SelectedFanCurve":{"Name":"Constant"}},
        {"NickName":"Extra","Identifier":"/lpc/nct6798d/control/11","Enable":true,"SelectedFanCurve":{"Name":"Constant"}},
        {"NickName":"Wrong chip","Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"Constant"}},
        {"NickName":"Follower","Identifier":"/lpc/nct6798d/control/3","Enable":true,"SelectedFanCurve":{"Name":"Follow"}}
      ]
    }}"#;
    let Import { config, notes } = from_json(json, Some(&board)).unwrap();
    assert_eq!(
        config
            .channels
            .iter()
            .map(|c| (c.index, c.name.as_str(), c.profile.as_deref()))
            .collect::<Vec<_>>(),
        [
            (0, "Water pump", None),
            (3, "Chassis", None),
            (10, "Auxiliary", Some("Constant"))
        ]
    );
    assert!(noted(
        &notes.not_carried,
        "Pump name in export",
        "below the pump floor of 50%"
    ));
    assert!(noted(
        &notes.not_carried,
        "Extra",
        "index 11 is outside the 11 available headers"
    ));
    assert!(noted(&notes.not_carried, "Wrong chip", "a different board"));
    assert!(noted(&notes.not_carried, "Follower", "a different board"));
    assert!(noted(&notes.carried_over, "Case fan", "Auxiliary uses"));
    assert!(noted(
        &notes.carried_over,
        "Constant",
        "Ignore hysteresis at limits = true"
    ));
    assert!(matches!(
        config.profiles[0].function.kind,
        FunctionKind::Standard {
            ignore_hysteresis_at_limits: Some(true),
            ..
        }
    ));

    let floor = std::str::from_utf8(json).unwrap().replace("\"MinimumPercent\":49", "\"MinimumPercent\":50");
    let config = from_json(floor.as_bytes(), Some(&board)).unwrap().config;
    assert_eq!(config.channels[0].profile.as_deref(), Some("Constant"));
    assert_eq!(config.channels[0].min_duty, 50);
}

#[test]
fn reports_each_control_when_the_export_and_board_chips_do_not_match() {
    let board = BoardDescription {
        chip: "NCT6798D",
        ..*TEST_BOARD
    };
    let json = br#"{"FanControl":{"FanCurves":[{"Name":"Constant","Percent":62}],
        "Controls":[{"Identifier":"/lpc/nct6687d/control/0","NickName":"CPU","Enable":true,
                     "SelectedFanCurve":{"Name":"Constant"}},
                    {"Identifier":"/lpc/nct6687d/control/2","NickName":"Rear","Enable":false}]}}"#;
    let Import { config, notes } = from_json(json, Some(&board)).unwrap();
    assert!(config.channels.is_empty());
    assert!(noted(&notes.not_carried, "CPU", "a different board"));
    assert!(noted(&notes.not_carried, "Rear", "a different board"));
    assert_eq!(config.profiles[0].name, "Constant");

    let Import { config, notes } = from_json(json, None).unwrap();
    assert!(config.channels.is_empty());
    assert!(noted(&notes.not_carried, "CPU", "No supported board description"));
    assert!(noted(&notes.not_carried, "Rear", "No supported board description"));
}

#[test]
fn nested_maximum_orders_dependencies_and_omits_unknown_or_cyclic_mixes() {
    let json = br#"{"FanControl":{"FanCurves":[
        {"Name":"Top","SelectedMixFunction":0,"SelectedFanCurves":[{"Name":"M"},{"Name":"A"},{"Name":"B"}]},
        {"Name":"Cycle","SelectedMixFunction":0,"SelectedFanCurves":[{"Name":"Cycle"},{"Name":"A"}]},
        {"Name":"Unverified","SelectedMixFunction":9,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"M","SelectedMixFunction":0,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"A","Percent":43},{"Name":"B","Percent":60}],
        "Controls":[
          {"Identifier":"/lpc/nct6687d/control/0","Enable":true,"SelectedFanCurve":{"Name":"Top"}},
          {"Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"Cycle"}},
          {"Identifier":"/lpc/nct6687d/control/3","Enable":true,"SelectedFanCurve":{"Name":"Unverified"}}]}}"#;
    let Import {config, notes} = from_json(json, Some(TEST_BOARD)).unwrap();
    assert_eq!(config.profiles.iter().map(|p|p.name.as_str()).collect::<Vec<_>>(), ["A","B","M","Top"]);
    assert_eq!(config.profiles[3].curve.inputs().collect::<Vec<_>>(), ["M","A","B"]);
    assert_eq!(config.channels[0].profile.as_deref(),Some("Top"));
    assert!(config.channels[1..].iter().all(|c| c.profile.is_none()));
    assert!(noted(&notes.not_carried,"Cycle","cyclic"));
    assert!(noted(&notes.not_carried,"Unverified","verified percentage"));
}

#[test]
fn imports_timed_percent_profiles_offsets_and_follow_transforms() {
    let json = br#"{"FanControl":{
        "CustomSensors":[{"Identifier":"Scaled","NickName":"Scaled","Offset":-5.5,"Proportional":true,
            "SelectedTempSource":{"Identifier":"/intelcpu/0/temperature/22"}}],
        "FanCurves":[
          {"Name":"Fan","SelectedTempSource":{"Identifier":"Scaled"},"IdleFanSpeed":30,"LoadFanSpeed":80,
            "IdleTemperature":50,"LoadTemperature":70,"SelectedResponseTime":3},
          {"Name":"Adaptive","SelectedTempSource":{"Identifier":"Scaled"},"IdleTemperature":50,"LoadTemperature":75,
            "MinimumFanSpeed":20,"MaximumFanSpeed":100,"Step":2,"Deadband":3,"ResponseTime":2},
          {"Name":"Sync","SelectedControl":{"Identifier":"/lpc/nct6687d/control/0"},"SelectedOffset":-10,"Proportional":true}],
        "Controls":[
          {"Identifier":"/lpc/nct6687d/control/0","Enable":true,"SelectedFanCurve":{"Name":"Fan"},"MinimumPercent":40},
          {"Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"Sync"}}]}}"#;
    let config = from_json(json, Some(TEST_BOARD)).unwrap().config;
    assert!(matches!(config.sensors[0].kind, SensorKind::Offset { degrees:-5.5, proportional:true, .. }));
    assert_eq!(config.profiles[0].curve,Kind::Trigger {response:3,response_down:None});
    assert_eq!(config.profiles[1].curve,Kind::Load {step:2,deadband:3,response:2});
    assert_eq!(config.profiles[2].curve,Kind::Sync {source:"Fan".into(), offset:-10,proportional:true});
    assert_eq!(config.channels[1].min_duty,40);
    assert_eq!(config.channels[1].profile.as_deref(),Some("Sync"));
    assert_eq!(Config::from_toml(&config.to_toml()).unwrap(),config);
}

#[test]
fn legacy_main_with_both_names_and_v288_timing_fields() {
    let json = br#"{"Main":{"Controls":[],"FanCurves":[
        {"Name":"Feedback","SelectedTempSource":{"Identifier":"/intelcpu/0/temperature/12","Name":"CPU Package","NickName":"Processor"},
         "IdleTemperature":50,"LoadTemperature":75,"MinFanSpeed":20,"MaxFanSpeed":100,"Step":2,"Deadband":3,"SelectedResponseTime":2},
        {"Name":"Switch","SelectedTempSource":{"Identifier":"/gpu-nvidia/0/temperature/0"},
         "IdleFanSpeed":30,"LoadFanSpeed":80,"IdleTemperature":50,"LoadTemperature":70,
         "ResponseTimeConfig":{"ResponseTimeUp":3,"ResponseTimeDown":7}}
    ]}}"#;
    let cfg = from_json(json,Some(TEST_BOARD)).unwrap().config;
    assert_eq!(cfg.profiles.len(), 2);
    assert_eq!(cfg.profiles[0].sensor, SOURCE_CPU_PACKAGE);
    assert_eq!(cfg.profiles[0].curve, Kind::Load {response:2,step:2,deadband:3});
    assert_eq!(cfg.profiles[1].curve, Kind::Trigger {response:3,response_down:Some(7)});
}

#[test]
fn unselected_legacy_input_omits_only_the_broken_mix() {
    let json = br#"{"Main":{"Controls":[],"CustomSensors":[
        {"Identifier":"Mix/Test","Name":"Test","SelectedMixFunction":0,"SelectedSensors":[{},{"Identifier":"/gpu-nvidia/0/temperature/0"}]}
    ],"FanCurves":[{"Name":"Fixed","Percent":45}]}}"#;
    let result = from_json(json, Some(TEST_BOARD)).unwrap();
    assert!(result.config.sensors.is_empty());
    assert_eq!(result.config.profiles.len(), 1);
    assert!(result.notes.not_carried.iter().any(|n| n.name == "Test"));
}

#[test]
fn v288_curve_mix_ids_preserve_operand_order_and_nested_assignments() {
    // Unlike sensor mixes, curve IDs 1, 2 and 3 mean sum, average and minimum.
    let json = br#"{"FanControl":{"FanCurves":[
        {"Name":"Difference","SelectedMixFunction":4,"SelectedFanCurves":[{"Name":"Total"},{"Name":"Low"},{"Name":"A"}]},
        {"Name":"Total","SelectedMixFunction":1,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"Mean","SelectedMixFunction":2,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"Low","SelectedMixFunction":3,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"RPM","CommandMode":1,"SelectedMixFunction":1,"SelectedFanCurves":[{"Name":"A"},{"Name":"B"}]},
        {"Name":"Broken","SelectedMixFunction":3,"SelectedFanCurves":[{"Name":"A"},{"Name":"Missing"}]},
        {"Name":"A","Percent":37},{"Name":"B","Percent":20}],
        "Controls":[
          {"Identifier":"/lpc/nct6687d/control/0","Enable":true,"SelectedFanCurve":{"Name":"Difference"}},
          {"Identifier":"/lpc/nct6687d/control/2","Enable":true,"SelectedFanCurve":{"Name":"RPM"}},
          {"Identifier":"/lpc/nct6687d/control/3","Enable":true,"SelectedFanCurve":{"Name":"Broken"}}]}}"#;
    let cfg = from_json(json, Some(TEST_BOARD)).unwrap().config;
    assert_eq!(cfg.channels[0].profile.as_deref(), Some("Difference"));
    assert!(cfg.channels[1..].iter().all(|channel| channel.profile.is_none()));
    for (name, expected) in [
        ("Total", Operation::Sum),
        ("Mean", Operation::Average),
        ("Low", Operation::Min),
        ("Difference", Operation::Subtract),
    ] {
        let profile = cfg.profiles.iter().find(|p| p.name == name).unwrap();
        assert!(matches!(profile.curve, Kind::Mix { operation, .. } if operation == expected));
    }
    assert_eq!(cfg.profiles.last().unwrap().curve.inputs().collect::<Vec<_>>(), ["Total", "Low", "A"]);
    assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
}

#[test]
fn gigabyte_amd_and_nvapi_mix_with_unwired_header() {
    let board = crate::board::lookup("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2").unwrap();
    let json = br#"{"FanControl":{
        "CustomSensors":[{"Identifier":"Mix/Test","NickName":"Test","SelectedMixFunction":1,
          "SelectedSensors":[{"Identifier":"/amdcpu/0/temperature/2"},{"Identifier":"NVApiWrapper/0-Test/sensor/0"}]}],
        "FanCurves":[{"Name":"Slope","MinimumTemperature":35,"MaximumTemperature":75,
          "MinimumFanSpeed":0,"MaximumFanSpeed":95,"SelectedTempSource":{"Identifier":"Mix/Test"}}],
        "Controls":[{"Identifier":"/lpc/it8689e/control/2","Enable":true,"SelectedStart":36,"SelectedStop":18,
                     "SelectedFanCurve":{"Name":"Slope"}},
                    {"Identifier":"/lpc/it8689e/control/3","Enable":true,"MinimumPercent":49,"SelectedFanCurve":{"Name":"Slope"}},
                    {"Identifier":"/lpc/it8689e/control/5","Enable":true,"SelectedFanCurve":{"Name":"Slope"}}]}}"#;
    let Import { config, .. } = from_json(json, Some(board)).unwrap();
    assert_eq!(config.channels.len(), 2);
    assert_eq!(config.channels[0].profile.as_deref(), Some("Slope"));
    assert_eq!(config.channels[0].start_duty, 36);
    assert_eq!(config.channels[0].stop_duty, 18);
    assert!(config.channels[1].profile.is_none());
    assert_eq!(config.sensors[0].kind.sources(), [SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE]);
    assert!(builtin_source("NVApiWrapper/1-Test/sensor/0", "").is_none());
    assert!(builtin_source("NVApiWrapper/0-Test/sensor/1", "").is_none());
    assert!(builtin_source("/amdcpu/0/temperature/3", "").is_none());
}
