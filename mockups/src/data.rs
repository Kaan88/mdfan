//! The sample data the mockups show: the owner's machine, made up but realistic.
//!
//! MSI MPG Z790 Carbon WiFi, NCT6687D Super I/O. Eight fan headers, six used; the derived
//! sensors of `docs/config.example.toml`. Every history series is a seeded walk, so the
//! pictures are the same on every run.

/// The window's size (logical px), and the host's minimum.
pub const W: f32 = 1100.0;
pub const H: f32 = 720.0;
pub const MIN: (f32, f32) = (860.0, 600.0);

/// One fan header of the board.
pub struct Fan {
    /// The header's name on the board.
    pub header: &'static str,
    /// The name the owner gave it; the header's own name when unused.
    pub name: &'static str,
    /// The profile that drives it; `None` is BIOS control.
    pub profile: Option<&'static str>,
    /// The duty the engine applies now, in percent; `None` when not controlled.
    pub pct: Option<f32>,
    /// The tach's reading; `None` is a header with no tach line.
    pub rpm: Option<u16>,
    /// The channel's configured minimum duty.
    pub min_pct: Option<f32>,
}

/// A small note on the Channels page: the pump must never run below half speed.
pub const PUMP_NOTE: &str = "never below 50 %";

pub const FANS: [Fan; 8] = [
    Fan {
        header: "CPU_FAN",
        name: "Radiator",
        profile: Some("Radiator"),
        pct: Some(26.0),
        rpm: Some(948),
        min_pct: Some(25.0),
    },
    Fan {
        header: "PUMP_FAN",
        name: "Pump",
        profile: Some("Pump"),
        pct: Some(60.0),
        rpm: Some(1327),
        min_pct: Some(58.0),
    },
    Fan {
        header: "SYS_FAN1",
        name: "Back",
        profile: Some("Case"),
        pct: Some(44.0),
        rpm: Some(1110),
        min_pct: Some(30.0),
    },
    Fan {
        header: "SYS_FAN2",
        name: "Bottom",
        profile: Some("Case"),
        pct: Some(44.0),
        // SYS_FAN2 has no tach line on this board.
        rpm: None,
        min_pct: Some(30.0),
    },
    Fan {
        header: "SYS_FAN3",
        name: "SYS_FAN3",
        profile: None,
        pct: None,
        rpm: Some(0),
        min_pct: None,
    },
    Fan {
        header: "SYS_FAN4",
        name: "Side Middle",
        profile: Some("Case"),
        pct: Some(44.0),
        // SYS_FAN4 has no tach line on this board.
        rpm: None,
        min_pct: Some(30.0),
    },
    Fan {
        header: "SYS_FAN5",
        name: "Side",
        profile: Some("Case"),
        pct: Some(44.0),
        rpm: None,
        min_pct: Some(30.0),
    },
    Fan {
        header: "SYS_FAN6",
        name: "SYS_FAN6",
        profile: None,
        pct: None,
        rpm: Some(0),
        min_pct: None,
    },
];

/// One derived sensor, as the config defines it.
pub struct Sensor {
    pub name: &'static str,
    /// What the kind is, in plain words: the list's second line.
    pub kind: &'static str,
    /// The live value, in °C.
    pub value: f32,
    /// The time-average's input and window, when the kind is a time average.
    pub source: Option<&'static str>,
    pub window: Option<u32>,
    /// The mix's function and inputs, when the kind is a mix.
    pub mix_fn: Option<&'static str>,
    pub mix_sources: &'static [&'static str],
}

pub const SENSORS: [Sensor; 4] = [
    Sensor {
        name: "CPU Avg",
        kind: "Time average · 20 s",
        value: 56.2,
        source: Some("CPU package"),
        window: Some(20),
        mix_fn: None,
        mix_sources: &[],
    },
    Sensor {
        name: "GPU Avg",
        kind: "Time average · 10 s",
        value: 68.7,
        source: Some("GPU core"),
        window: Some(10),
        mix_fn: None,
        mix_sources: &[],
    },
    Sensor {
        name: "CPU+GPU Avg",
        kind: "Mix · average",
        value: 62.4,
        source: None,
        window: None,
        mix_fn: Some("Average"),
        mix_sources: &["CPU Avg", "GPU Avg"],
    },
    Sensor {
        name: "Case Temp",
        kind: "Mix · maximum",
        value: 68.7,
        source: None,
        window: None,
        mix_fn: Some("Maximum"),
        mix_sources: &["CPU+GPU Avg", "GPU Avg"],
    },
];

/// The two temperatures read straight from the hardware.
pub const CPU_PACKAGE: f32 = 57.7;
pub const GPU_CORE: f32 = 70.3;

/// One speed profile: the curve's points and the response numbers, in plain words. The
/// response numbers are drawn by the Curves screen only for the selected profile, so a few
/// are read nowhere; they stay here as the model of the design.
#[allow(dead_code)] // the model of all three profiles, drawn one at a time
pub struct Profile {
    pub name: &'static str,
    /// The sensor the curve reads.
    pub sensor: &'static str,
    /// `(°C, %)` points, rising.
    pub points: &'static [(f32, f32)],
    /// Raise the speed when the input passes the target plus this (°C).
    pub raise_by: f32,
    /// Lower it when the input falls below the target less this (°C).
    pub fall_by: f32,
    /// The least time a rise must hold before the speed follows (s).
    pub rise_after: u32,
    /// The least time a fall must hold before the speed follows (s).
    pub fall_after: u32,
    /// The largest step up per response (percentage points).
    pub rise_step: u32,
    /// The largest step down per response (percentage points).
    pub fall_step: u32,
    /// The smallest change the engine bothers to make (percentage points).
    pub least_step: u32,
}

pub const PROFILES: [Profile; 3] = [
    Profile {
        name: "Radiator",
        sensor: "CPU Avg",
        points: &[(20.0, 25.0), (55.0, 25.0), (70.0, 35.0), (80.0, 45.0), (88.0, 55.0), (93.0, 70.0), (98.0, 100.0)],
        raise_by: 2.0,
        fall_by: 4.0,
        rise_after: 3,
        fall_after: 8,
        rise_step: 4,
        fall_step: 2,
        least_step: 1,
    },
    Profile {
        name: "Pump",
        sensor: "CPU Avg",
        points: &[(20.0, 60.0), (65.0, 60.0), (85.0, 75.0), (95.0, 100.0)],
        raise_by: 2.0,
        fall_by: 5.0,
        rise_after: 3,
        fall_after: 10,
        rise_step: 5,
        fall_step: 3,
        least_step: 1,
    },
    Profile {
        name: "Case",
        sensor: "Case Temp",
        points: &[(20.0, 30.0), (50.0, 30.0), (60.0, 35.0), (70.0, 45.0), (78.0, 58.0), (85.0, 75.0), (92.0, 100.0)],
        raise_by: 2.0,
        fall_by: 4.0,
        rise_after: 3,
        fall_after: 8,
        rise_step: 4,
        fall_step: 2,
        least_step: 1,
    },
];

/// The piece of the curve at `t`: linear between the two points around it, as the engine reads it.
pub fn duty_at(points: &[(f32, f32)], t: f32) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    if t <= points[0].0 {
        return points[0].1;
    }
    for w in points.windows(2) {
        let (t0, d0) = (w[0].0, w[0].1);
        let (t1, d1) = (w[1].0, w[1].1);
        if t <= t1 {
            return d0 + (t - t0) / (t1 - t0) * (d1 - d0);
        }
    }
    points[points.len() - 1].1
}

/// A seeded history of `n` readings ending at `end`, wandering `span` around it. The same seed
/// gives the same series, so every run of the mockups draws the same picture.
pub fn series(seed: u64, end: f32, span: f32, n: usize) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut noise = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % 2000) as f32 / 1000.0 - 1.0
    };
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let wave = ((out.len() as f32 / n as f32) * std::f32::consts::TAU * 1.7 + seed as f32).sin() * 0.55;
        out.push(end + span * (wave + noise() * 0.45));
    }
    // Tilt the whole series so the last reading is exactly the live value, then smooth it
    // twice, so a history looks like a sensor's trace and not like noise.
    let drift = out[n - 1] - end;
    for (i, v) in out.iter_mut().enumerate() {
        *v -= drift * (i as f32 / (n - 1).max(1) as f32);
    }
    for _ in 0..2 {
        for i in 1..n - 1 {
            out[i] = out[i - 1] * 0.25 + out[i] * 0.5 + out[i + 1] * 0.25;
        }
    }
    out
}

/// The whole series shifted so its last value is exactly `end` (the first attempt, kept simple).
/// `series` already ends at `end`; this is only the scale the sparklines draw over.
pub fn span_of(s: &[f32]) -> (f32, f32) {
    let lo = s.iter().copied().fold(f32::INFINITY, f32::min);
    let hi = s.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let pad = ((hi - lo) * 0.15).max(0.2);
    (lo - pad, hi + pad)
}
/// The live value of a sensor by name: the two hardware readings or a derived sensor.
pub fn sensor_value(name: &str) -> f32 {
    match name {
        "CPU package" => CPU_PACKAGE,
        "GPU core" => GPU_CORE,
        _ => SENSORS.iter().find(|s| s.name == name).map_or(0.0, |s| s.value),
    }
}

/// The input sensor of a profile, by the profile's name.
pub fn profile_sensor(profile: &str) -> &'static str {
    PROFILES.iter().find(|p| p.name == profile).map_or("", |p| p.sensor)
}

/// The fans a profile drives, in header order: what an edit to it changes.
pub fn used_by(profile: &str) -> Vec<&'static str> {
    FANS.iter().filter(|f| f.profile == Some(profile)).map(|f| f.name).collect()
}

/// The sensors that stop reporting when GPU core goes missing, after their windows run out:
/// the GPU's own average and every mix that reads it.
pub const GPU_DEPENDENT: [&str; 3] = ["GPU Avg", "CPU+GPU Avg", "Case Temp"];
