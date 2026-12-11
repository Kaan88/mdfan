//! The pure logic of the UI: status-to-row formatting, the engine state line, and the curve
//! editor's geometry. No painter, no window, no clock (times and statuses come in as
//! arguments), so every rule of the interface is testable here.

use fanctl_core::config::{Channel, Config, PUMP_CHANNEL};
use fanctl_core::status::{EngineState, StatusBlock};
use mdshared_ui::gfx::Rect;

/// The engine's last tick may be this many ms old before the UI says "engine not running".
pub const STALE_MS: u64 = 5000;

/// The host reports a wheel turn as notches × [`WHEEL_LINE`], touchpad fractions included.
pub const WHEEL_LINE: f32 = 48.0;

// ---- status to text ---------------------------------------------------------------------------

/// A temperature as the Overview shows it.
pub fn temp_text(v: f32) -> String {
    if v.is_nan() {
        "\u{2014}".to_string() // em dash: no value
    } else {
        format!("{v:.1} \u{b0}C")
    }
}

/// A duty in percent as the Overview shows it.
pub fn pct_text(v: f32) -> String {
    if v.is_nan() {
        "\u{2014}".to_string()
    } else {
        format!("{v:.0} %")
    }
}

/// The PWM register (0..=255) as a duty percentage.
pub fn pwm_text(raw: u8) -> String {
    format!("{:.1} %", f32::from(raw) / 2.55)
}

/// RPM cell: the three tach-less fans show "no tach" while the engine controls them.
pub fn rpm_text(rpm: u16, controlled: bool, running: bool) -> String {
    if rpm == 0 && controlled && running {
        "no tach".to_string()
    } else {
        rpm.to_string()
    }
}

/// One row of the Overview's channel table.
pub struct ChannelRow {
    pub name: String,
    pub profile: String,
    pub target: String,
    pub applied: String,
    pub pwm: String,
    pub rpm: String,
    pub mode: String,
}

/// The Overview's eight channel rows: names and profiles from the config, the live cells from
/// the status block. A channel missing from the config shows as `Channel <i>` (BIOS).
pub fn channel_rows(config: &Config, status: &StatusBlock) -> Vec<ChannelRow> {
    let running = status.state() == EngineState::Running;
    let mut rows = Vec::with_capacity(fanctl_core::config::CHANNEL_COUNT);
    for (i, st) in status.channels.iter().enumerate() {
        let index = i as u8;
        let channel = config.channels.iter().find(|c| c.index == index);
        let profile = channel.map_or_else(|| "BIOS".to_string(), |c| {
            c.profile.clone().unwrap_or_else(|| "BIOS".into())
        });
        rows.push(ChannelRow {
            name: channel.map_or_else(|| format!("Channel {index}"), |c| c.name.clone()),
            profile,
            target: pct_text(st.target_duty),
            applied: pct_text(st.applied_duty),
            pwm: pwm_text(st.pwm_raw),
            rpm: rpm_text(st.rpm, st.controlled == 1, running),
            mode: if st.manual == 1 { "manual" } else { "auto" }.to_string(),
        });
    }
    rows
}

/// The Overview's temperature lines: (name, value) for CPU package, GPU core and every custom
/// sensor the engine reports.
pub fn sensor_lines(status: &StatusBlock) -> Vec<(String, String)> {
    let mut lines = vec![
        (
            "CPU package".to_string(),
            temp_text(status.cpu_package),
        ),
        ("GPU core".to_string(), temp_text(status.gpu_core)),
    ];
    for (name, value) in status.sensors() {
        lines.push((name.to_string(), temp_text(value)));
    }
    lines
}

/// A profile sensor's current temperature: the built-ins by field, custom sensors by name.
pub fn sensor_value(status: &StatusBlock, sensor: &str) -> f32 {
    use fanctl_core::config::{SOURCE_CPU_PACKAGE, SOURCE_GPU_CORE};
    match sensor {
        SOURCE_CPU_PACKAGE => status.cpu_package,
        SOURCE_GPU_CORE => status.gpu_core,
        _ => status
            .sensors()
            .find(|(n, _)| *n == sensor)
            .map_or(f32::NAN, |(_, v)| v),
    }
}

/// The engine state line: `running`, `config error` with the message, `failed`, `stopped`, or
/// `engine not running` when there is no status block or its last tick is older than
/// [`STALE_MS`]. `now_unix_ms` is the wall clock of this call.
pub fn engine_line(status: Option<&StatusBlock>, now_unix_ms: u64) -> String {
    let Some(block) = status else {
        return "engine not running".to_string();
    };
    if is_stale(block, now_unix_ms) {
        return "engine not running".to_string();
    }
    match block.state() {
        EngineState::Running => "running".to_string(),
        EngineState::ConfigError => {
            let message = block.message();
            if message.is_empty() {
                "config error".to_string()
            } else {
                format!("config error: {message}")
            }
        }
        EngineState::Failed => "failed".to_string(),
        EngineState::Stopped => "stopped".to_string(),
        EngineState::Starting => "starting".to_string(),
        EngineState::Paused => match block.message() {
            "" => "paused".to_string(),
            message => format!("paused: {message}"),
        },
    }
}

/// Whether the engine line's text would change between two blocks, without formatting the two
/// strings: the state word, the message bytes, or a crossing of the staleness bound. The tick
/// asks this every second.
pub fn engine_changed(old: Option<&StatusBlock>, new: Option<&StatusBlock>, now_unix_ms: u64) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            a.state != b.state
                || a.message != b.message
                || is_stale(a, now_unix_ms) != is_stale(b, now_unix_ms)
        }
        _ => true,
    }
}

fn is_stale(block: &StatusBlock, now_unix_ms: u64) -> bool {
    block.unix_ms.abs_diff(now_unix_ms) > STALE_MS
}

/// Whether Apply may fire: only with unsaved changes. The button is drawn disabled and is no
/// Tab stop otherwise, and this is the rule its activation checks too.
pub fn apply_enabled(dirty: bool) -> bool {
    dirty
}

/// The footer's state line. A load error keeps its place in front of the save state until a
/// save succeeds clears it: the file on disk is not the UI's, and the user should keep seeing
/// why.
pub fn footer_state(dirty: bool, fresh: bool, load_error: Option<&str>) -> String {
    let state = if dirty {
        "unsaved changes"
    } else if fresh {
        "not saved yet"
    } else {
        "saved"
    };
    match load_error {
        Some(error) => format!("{error} \u{2014} {state}"),
        None => state.to_string(),
    }
}

/// Splits the host's wheel delta (`notches × WHEEL_LINE`, a touchpad's device fractions
/// included) into whole notches to step a number field by, and the fraction kept for the next
/// turn. A wheel reports whole multiples; a touchpad's halves and quarters accumulate until a
/// whole notch is reached.
pub fn wheel_notches(dy: f32, remainder: f32) -> (f32, f32) {
    let total = dy / WHEEL_LINE + remainder;
    let whole = total.trunc();
    (whole, total - whole)
}

/// The wall clock in milliseconds since the Unix epoch.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---- curve editor geometry --------------------------------------------------------------------

/// The graph's axes: 20..110 °C across, 0..100 % down.
pub const TEMP_MIN: f32 = 20.0;
pub const TEMP_MAX: f32 = 110.0;

/// Plot rectangle (from the window's layout) to temperature.
pub fn temp_of_x(x: f32, plot: Rect) -> f32 {
    if plot.w <= 0.0 {
        return TEMP_MIN;
    }
    TEMP_MIN + (x - plot.x) / plot.w * (TEMP_MAX - TEMP_MIN)
}

/// Plot rectangle to duty.
pub fn duty_of_y(y: f32, plot: Rect) -> f32 {
    if plot.h <= 0.0 {
        return 0.0;
    }
    (plot.bottom() - y) / plot.h * 100.0
}

/// Temperature to x in the plot rectangle.
pub fn x_of_temp(t: f32, plot: Rect) -> f32 {
    plot.x + (t - TEMP_MIN) / (TEMP_MAX - TEMP_MIN) * plot.w
}

/// Duty to y in the plot rectangle (0 % at the bottom).
pub fn y_of_duty(d: u8, plot: Rect) -> f32 {
    plot.bottom() - f32::from(d) / 100.0 * plot.h
}

/// Half a degree, the temperature snap grid.
pub fn snap_temp(t: f32) -> f32 {
    (t * 2.0).round() / 2.0
}

/// One percent, the duty snap grid, clamped to 0..=100.
pub fn snap_duty(d: f32) -> u8 {
    d.round().clamp(0.0, 100.0) as u8
}

/// The point under `(x, y)` (window px), within a pointer's reach, or `None`.
pub fn point_at(points: &[(f32, u8)], plot: Rect, x: f32, y: f32) -> Option<usize> {
    const REACH: f32 = 8.0;
    points.iter().position(|&(t, d)| {
        let px = x_of_temp(t, plot);
        let py = y_of_duty(d, plot);
        (px - x).hypot(py - y) <= REACH
    })
}

/// Where dragging point `i` to `(temp, duty)` lands: duty snapped to one percent and clamped
/// to 0..=100, temperature snapped to half a degree and clamped to the plot's range, and then
/// kept strictly between the point's neighbours (the neighbours win over the grid: when they
/// are closer than one snap step, the temperature stays where it is).
pub fn drag_point(points: &[(f32, u8)], i: usize, temp: f32, duty: f32) -> (f32, u8) {
    let Some(old) = points.get(i) else {
        return (TEMP_MIN, 0);
    };
    let duty = snap_duty(duty);
    let temp = temp.clamp(TEMP_MIN, TEMP_MAX);
    let snapped = snap_temp(temp);
    let lo = if i == 0 { f32::NEG_INFINITY } else { points[i - 1].0 + 0.5 };
    let hi = if i + 1 == points.len() {
        f32::INFINITY
    } else {
        points[i + 1].0 - 0.5
    };
    let temp = if lo > hi {
        old.0 // no room to move between the neighbours
    } else if snapped < lo || snapped > hi {
        snapped.clamp(lo, hi)
    } else {
        snapped
    };
    (temp, duty)
}

/// A new point at `(temp, duty)` (snapped): its place in the list and its value, or `None`
/// when it would not sit strictly between its neighbours (the list keeps at least its ends).
pub fn insert_point(points: &[(f32, u8)], temp: f32, duty: f32) -> Option<(usize, (f32, u8))> {
    let t = snap_temp(temp.clamp(TEMP_MIN, TEMP_MAX));
    let d = snap_duty(duty);
    let index = points.partition_point(|&(pt, _)| pt < t);
    let lo = if index == 0 { f32::NEG_INFINITY } else { points[index - 1].0 };
    let hi = if index == points.len() { f32::INFINITY } else { points[index].0 };
    (lo < t && t < hi).then_some((index, (t, d)))
}

/// The list without point `i`; `None` when it is the last-but-one allowed (at least two points
/// stay) or `i` is out of range.
pub fn remove_point(points: &[(f32, u8)], i: usize) -> Option<Vec<(f32, u8)>> {
    if points.len() <= 2 || i >= points.len() {
        return None;
    }
    let mut out = points.to_vec();
    out.remove(i);
    Some(out)
}

/// The curve's duty at `temp`: straight lines between the points, held flat at the ends.
/// Fewer than one point, or a NaN temperature, gives NaN.
pub fn duty_at(points: &[(f32, u8)], temp: f32) -> f32 {
    if points.is_empty() || temp.is_nan() {
        return f32::NAN;
    }
    if temp <= points[0].0 {
        return f32::from(points[0].1);
    }
    let last = points[points.len() - 1];
    if temp >= last.0 {
        return f32::from(last.1);
    }
    for pair in points.windows(2) {
        let (t0, d0) = (pair[0].0, f32::from(pair[0].1));
        let (t1, d1) = (pair[1].0, f32::from(pair[1].1));
        if temp >= t0 && temp <= t1 {
            let f = (temp - t0) / (t1 - t0);
            return d0 + f * (d1 - d0);
        }
    }
    f32::from(last.1)
}

/// The channel entries the UI edits, one per header 0..=7: a config without an entry for a
/// header gets a BIOS one, so every row edits a real entry.
pub fn expand_channels(channels: Vec<Channel>) -> Vec<Channel> {
    let mut out = Vec::with_capacity(fanctl_core::config::CHANNEL_COUNT);
    for i in 0..fanctl_core::config::CHANNEL_COUNT {
        let index = i as u8;
        if let Some(c) = channels.iter().find(|c| c.index == index) {
            out.push(c.clone());
        } else {
            out.push(Channel {
                index,
                name: format!("Channel {index}"),
                profile: None,
                min_duty: 0,
            });
        }
    }
    out
}

/// The pump's floor the config enforces (shown beside the pump's min_duty field).
pub fn min_duty_floor(index: u8) -> u8 {
    if index == PUMP_CHANNEL {
        fanctl_core::config::PUMP_MIN_DUTY
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::config::CHANNEL_COUNT;
    use fanctl_core::status::ChannelStatus;

    fn block() -> StatusBlock {
        StatusBlock::default()
    }

    fn chan(rpm: u16, pwm: u8, manual: u8, controlled: u8, target: f32, applied: f32) -> ChannelStatus {
        ChannelStatus { rpm, pwm_raw: pwm, manual, controlled, identify: 0, _pad: [0; 2], target_duty: target, applied_duty: applied }
    }

    // ---- formatting ---------------------------------------------------------------------------

    #[test]
    fn missing_values_show_a_dash() {
        assert_eq!(temp_text(f32::NAN), "\u{2014}");
        assert_eq!(pct_text(f32::NAN), "\u{2014}");
        assert_eq!(temp_text(45.25), "45.2 \u{b0}C");
        assert_eq!(pct_text(38.6), "39 %");
    }

    #[test]
    fn pwm_is_the_register_over_2_55() {
        assert_eq!(pwm_text(0), "0.0 %");
        assert_eq!(pwm_text(255), "100.0 %");
        assert_eq!(pwm_text(128), "50.2 %");
    }

    #[test]
    fn tach_less_fans_say_no_tach_only_when_controlled_and_running() {
        assert_eq!(rpm_text(0, true, true), "no tach");
        assert_eq!(rpm_text(0, true, false), "0");
        assert_eq!(rpm_text(0, false, true), "0");
        assert_eq!(rpm_text(1240, true, true), "1240");
    }

    #[test]
    fn overview_rows_come_from_config_and_status() {
        let mut config = Config::balanced();
        config.channels[4].profile = None; // SYS_FAN3 to the BIOS
        let mut status = block();
        status.cpu_package = 55.5;
        status.channels[0] = chan(1180, 89, 1, 1, 35.4, 34.9);
        status.channels[4] = chan(0, 64, 0, 0, f32::NAN, f32::NAN);
        let rows = channel_rows(&config, &status);
        assert_eq!(rows.len(), CHANNEL_COUNT);
        let r0 = &rows[0];
        assert_eq!(r0.name, "Radiator");
        assert_eq!(r0.profile, "Radiator");
        assert_eq!(r0.target, "35 %");
        assert_eq!(r0.applied, "35 %");
        assert_eq!(r0.pwm, "34.9 %");
        assert_eq!(r0.rpm, "1180");
        assert_eq!(r0.mode, "manual");
        let r4 = &rows[4];
        assert_eq!(r4.name, "SYS_FAN3");
        assert_eq!(r4.profile, "BIOS");
        assert_eq!(r4.target, "\u{2014}");
        assert_eq!(r4.applied, "\u{2014}");
        assert_eq!(r4.mode, "auto");
    }

    #[test]
    fn overview_lists_builtin_and_custom_sensors() {
        use fanctl_core::status::{SensorValue, MAX_SENSORS, NAME_LEN, write_padded};
        let mut status = block();
        status.cpu_package = 41.0;
        status.gpu_core = f32::NAN;
        status.sensor_count = 1;
        let mut name = [0u8; NAME_LEN];
        write_padded(&mut name, "CPU Avg");
        status.sensors[0] = SensorValue { name, value: 43.5 };
        let lines = sensor_lines(&status);
        assert_eq!(lines[0], ("CPU package".into(), "41.0 \u{b0}C".into()));
        assert_eq!(lines[1], ("GPU core".into(), "\u{2014}".into()));
        assert_eq!(lines[2], ("CPU Avg".into(), "43.5 \u{b0}C".into()));
        assert_eq!(lines.len(), 3);
        let _ = MAX_SENSORS;
    }

    #[test]
    fn profile_sensor_reads_builtin_and_custom() {
        use fanctl_core::status::{SensorValue, NAME_LEN, write_padded};
        let mut status = block();
        status.cpu_package = 50.0;
        status.gpu_core = 60.0;
        status.sensor_count = 1;
        let mut name = [0u8; NAME_LEN];
        write_padded(&mut name, "Case Temp");
        status.sensors[0] = SensorValue { name, value: 33.0 };
        assert_eq!(sensor_value(&status, "cpu_package"), 50.0);
        assert_eq!(sensor_value(&status, "gpu_core"), 60.0);
        assert_eq!(sensor_value(&status, "Case Temp"), 33.0);
        assert!(sensor_value(&status, "Nope").is_nan());
    }

    // ---- the engine line ----------------------------------------------------------------------

    #[test]
    fn engine_line_names_each_state() {
        let mut status = block();
        let now = unix_now_ms();
        status.unix_ms = now;
        for (state, want) in [
            (1u32, "running"),
            (3, "failed"),
            (4, "stopped"),
            (0, "starting"),
        ] {
            status.state = state;
            assert_eq!(engine_line(Some(&status), now), want);
        }
        assert_eq!(engine_line(None, now), "engine not running");
    }

    #[test]
    fn config_error_line_carries_the_message() {
        let mut status = block();
        let now = unix_now_ms();
        status.unix_ms = now;
        status.state = 2;
        status.set_message("profile \"Case\": temperatures must strictly increase");
        assert_eq!(
            engine_line(Some(&status), now),
            "config error: profile \"Case\": temperatures must strictly increase"
        );
        status.set_message("");
        assert_eq!(engine_line(Some(&status), now), "config error");
    }

    #[test]
    fn a_stale_tick_is_engine_not_running() {
        let mut status = block();
        let now = unix_now_ms();
        status.state = 1; // running, but the engine died
        status.unix_ms = now - STALE_MS - 1;
        assert_eq!(engine_line(Some(&status), now), "engine not running");
        status.unix_ms = now - STALE_MS + 100;
        assert_eq!(engine_line(Some(&status), now), "running");
    }

    #[test]
    fn engine_changed_compares_without_formatting() {
        let mut a = block();
        let mut b = block();
        let now = unix_now_ms();
        a.unix_ms = now;
        b.unix_ms = now;
        assert!(!engine_changed(Some(&a), Some(&a), now));
        assert!(!engine_changed(Some(&a), Some(&b), now));
        b.state = 3;
        assert!(engine_changed(Some(&a), Some(&b), now));
        b.state = a.state;
        b.set_message("config error: bad profile");
        assert!(engine_changed(Some(&a), Some(&b), now));
        // Crossing the staleness bound changes the line even with identical blocks.
        let mut old_tick = block();
        old_tick.state = 1;
        old_tick.unix_ms = now - STALE_MS + 100;
        let mut new_tick = old_tick;
        new_tick.unix_ms = now - STALE_MS - 100;
        assert!(engine_changed(Some(&old_tick), Some(&new_tick), now));
        assert!(engine_changed(None, Some(&a), now));
        assert!(!engine_changed(None, None, now));
    }

    // ---- the apply rule and the footer ---------------------------------------------------------

    #[test]
    fn apply_fires_only_with_unsaved_changes() {
        assert!(!apply_enabled(false));
        assert!(apply_enabled(true));
    }

    #[test]
    fn the_load_error_stays_in_the_footer_until_a_save_clears_it() {
        let error = Some("C:\\config.toml did not parse: expected `=`");
        assert_eq!(
            footer_state(false, false, error),
            "C:\\config.toml did not parse: expected `=` \u{2014} saved"
        );
        // Even after edits (dirty), the error keeps its place in front.
        assert_eq!(
            footer_state(true, false, error),
            "C:\\config.toml did not parse: expected `=` \u{2014} unsaved changes"
        );
        assert_eq!(footer_state(true, false, None), "unsaved changes");
        assert_eq!(footer_state(false, true, None), "not saved yet");
        assert_eq!(footer_state(false, false, None), "saved");
    }

    // ---- the wheel -----------------------------------------------------------------------------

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
    }

    // ---- the curve editor ---------------------------------------------------------------------

    const PLOT: Rect = Rect::new(50.0, 10.0, 200.0, 100.0);

    #[test]
    fn axes_map_both_ways() {
        assert_eq!(x_of_temp(TEMP_MIN, PLOT), PLOT.x);
        assert_eq!(x_of_temp(TEMP_MAX, PLOT), PLOT.right());
        assert_eq!(y_of_duty(0, PLOT), PLOT.bottom());
        assert_eq!(y_of_duty(100, PLOT), PLOT.y);
        assert!((temp_of_x(x_of_temp(65.0, PLOT), PLOT) - 65.0).abs() < 1e-4);
        assert!((duty_of_y(y_of_duty(40, PLOT), PLOT) - 40.0).abs() < 1e-4);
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
    fn every_header_gets_an_entry_to_edit() {
        let expanded = expand_channels(Config::balanced().channels);
        assert_eq!(expanded.len(), CHANNEL_COUNT);
        for (i, c) in expanded.iter().enumerate() {
            assert_eq!(c.index, i as u8);
        }
        // a config listing only two channels: the rest become BIOS rows
        let spare = expand_channels(vec![Channel {
            index: 5,
            name: "Side Middle".into(),
            profile: None,
            min_duty: 0,
        }]);
        assert_eq!(spare.len(), CHANNEL_COUNT);
        assert_eq!(spare[5].name, "Side Middle");
        assert_eq!(spare[0].name, "Channel 0");
        assert_eq!(spare[0].profile, None);
    }

    #[test]
    fn the_pump_keeps_its_floor() {
        assert_eq!(min_duty_floor(1), fanctl_core::config::PUMP_MIN_DUTY);
        assert_eq!(min_duty_floor(0), 0);
    }
}
