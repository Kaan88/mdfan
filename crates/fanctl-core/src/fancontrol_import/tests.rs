use super::*;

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
fn imports_curves_channels_and_shared_followers() {
    let Import { config, notes } = from_json(EXAMPLE).unwrap();
    let channels = &config.channels;
    assert_eq!(
        channels.iter().map(|c| c.index).collect::<Vec<_>>(),
        (0..8).collect::<Vec<_>>()
    );
    assert_eq!(channels[0].name, "CPU fan");
    assert_eq!(channels[0].min_duty, 28);
    assert_eq!(channels[1].min_duty, PUMP_MIN_DUTY);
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
        }
    );
    assert_eq!(config.profiles[1].speed_profile, [(34.0, 21), (77.0, 100)]);
    assert_eq!(config.profiles[2].speed_profile, [(0.0, 56), (99.99, 56)]);
    assert_eq!(config.profiles[2].sensor, SOURCE_CPU_PACKAGE);
    assert_eq!(config.profiles[3].function.step_size_max, 15);
    assert_eq!(config.profiles[3].function.step_size_max_decreasing, 7);
    assert!(noted(&notes.carried_over, "Follow", "shares"));
    for (name, detail) in [
        ("Front", "Different step limits"),
        ("CPU Duty", "limits = false"),
        ("CPU fan", "Start"),
        ("CPU fan", "Stop"),
        ("Pump", "pump floor"),
        ("Spare", "disabled"),
        ("Bottom", "disabled"),
        ("GPU fan", "no supported"),
        ("Combined duty", "Mix curve"),
        ("RPM", "RPM"),
        ("Side", "Board Duty"),
    ] {
        assert!(noted(&notes.not_carried, name, detail), "{name}: {detail}");
    }
}

#[test]
fn imports_sources_and_orders_custom_sensors_by_dependency() {
    let Import { config, notes } = from_json(EXAMPLE).unwrap();
    let sensor = |name: &str| &config.sensors.iter().find(|s| s.name == name).unwrap().kind;
    assert_eq!(config.sensors[0].name, "Smoothed");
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
        ("Difference", "Unsupported temperature mix"),
        ("File", "File custom sensor"),
        ("Offset", "Offset custom sensor"),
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
    let config = from_json(&bytes).unwrap().config;
    config.validate().unwrap();
    assert_eq!(Config::from_toml(&config.to_toml()).unwrap(), config);
}

#[test]
fn gives_a_clear_error_for_malformed_or_unrecognised_files() {
    let malformed = from_json(b"{\n  \"FanControl\": [}").unwrap_err();
    assert!(malformed.contains("Invalid Fan Control JSON"));
    assert!(malformed.contains("line 2"));
    assert!(from_json(b"{}").unwrap_err().contains("FanControl"));
    assert!(from_json(&[0xff]).unwrap_err().contains("UTF-8"));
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
    }}"#).unwrap();
    assert!(import.config.channels.iter().all(|c| c.profile.is_none()));
    assert!(noted(&import.notes.not_carried, "Rear", "Follow cycle"));
    assert!(noted(&import.notes.not_carried, "Front", "Follow cycle"));
    assert!(noted(&import.notes.not_carried, "Top", "duplicate controls"));
    assert!(noted(&import.notes.not_carried, "Spare", "duplicate controls"));
}
