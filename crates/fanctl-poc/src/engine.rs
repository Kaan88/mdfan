//! `engine`: the status the running mdfan engine publishes, and the active configuration the
//! other engine commands start from. Reads shared memory and files, no hardware.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fanctl_core::board::BoardDescription;
use fanctl_core::config::{Config, named_revision};
use fanctl_core::configurations::{Configurations, Name};
use fanctl_core::section_security::latest_status;
use fanctl_core::status::{EngineState, StatusBlock};
use serde_json::{Value, json};

use crate::report::{Answer, Out, degrees, tenth};

/// A status older than this is what a dead engine left behind: three of the longest poll
/// intervals.
const STALE_MS: u64 = 15_000;

/// The active configuration as it is stored.
pub fn active(board: &BoardDescription) -> Result<(Name, Config), String> {
    let configurations = Configurations::for_user().map_err(|error| error.to_string())?;
    let name = configurations.active().map_err(|error| format!("the active configuration could not be read: {error}"))?;
    let config = configurations.load(&name, Some(board)).map_err(|error| format!("the configuration {name} could not be read: {error}"))?;
    Ok((name, config))
}

/// Whether the engine runs this configuration as it is stored. An engine from before the name
/// was published reports the settings alone.
pub fn runs(block: &StatusBlock, name: &Name, config: &Config) -> bool {
    let revision = config.revision();
    block.config_revision == named_revision(revision, name.as_str()) || block.config_revision == revision
}

/// The active configuration, once the engine runs it: a measurement goes by its settings.
pub fn running(board: &BoardDescription, block: &StatusBlock) -> Result<(Name, Config), String> {
    let (name, config) = active(board)?;
    if runs(block, &name, &config) {
        Ok((name, config))
    } else {
        Err(format!("the engine does not run the configuration {name} as it is stored. If it was just changed, wait a few seconds and run this again."))
    }
}

/// Refuses a status no engine keeps up to date.
pub fn check_live(block: &StatusBlock, now_ms: u64) -> Result<(), String> {
    if block.state() == EngineState::Stopped {
        let message = block.message();
        let said = if message.is_empty() { String::new() } else { format!(" Its last message: {message}") };
        return Err(format!("the mdfan engine is not running.{said}"));
    }
    let age = now_ms.abs_diff(block.unix_ms);
    if age > STALE_MS {
        return Err(format!("the mdfan engine is not running: its last status is {} s old.", age / 1000));
    }
    Ok(())
}

fn state_name(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::ConfigError => "config_error",
        EngineState::Failed => "failed",
        EngineState::Stopped => "stopped",
        EngineState::Paused => "paused",
    }
}

/// The status as JSON. `active` is the stored active configuration. Fan, group and profile
/// names come from it, so they are null when the engine runs something else.
pub fn status_json(board: &BoardDescription, active: Option<&(Name, Config)>, block: &StatusBlock) -> Value {
    let config = active.filter(|(name, config)| runs(block, name, config)).map(|(_, config)| config);
    let headers: Vec<Value> = board.headers.iter().enumerate().map(|(index, header)| {
        let status = &block.channels[index];
        let channel = config.and_then(|config| config.channels.iter().find(|channel| usize::from(channel.index) == index));
        json!({
            "index": index,
            "name": header.name,
            "fan": channel.map(|channel| &channel.name),
            "group": config.and_then(|config| config.fan_group(index as u8)).and_then(|group| group.name.as_ref()),
            "profile": channel.and_then(|channel| config?.profile_for(channel)),
            "controlled": status.controlled == 1,
            "held": status.held(),
            "restarting": status.after_hold(),
            "rpm": (status.rpm_valid == 1).then_some(status.rpm),
            "applied_duty": tenth(status.applied_duty),
            "curve_duty": tenth(status.target_duty),
            "stalled": status.stalled == 1,
        })
    }).collect();
    json!({
        "board": board.name,
        "state": state_name(block.state()),
        "message": block.message(),
        "configuration": active.map(|(name, _)| name.as_str()),
        "configuration_loaded": config.is_some(),
        "tick": block.tick,
        "unix_ms": block.unix_ms,
        "cpu": tenth(block.cpu_package),
        "gpu": tenth(block.gpu_core),
        "sensors": block.sensors().map(|(name, value)| json!({ "name": name, "value": tenth(value) })).collect::<Vec<_>>(),
        "headers": headers,
    })
}

/// The published status. The engine may be writing it at this moment, so it is tried again.
fn published() -> Result<StatusBlock, String> {
    for _ in 0..5 {
        if let Some(block) = latest_status() {
            return Ok(block);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err("the mdfan engine is not running: it publishes no status.".into())
}

/// `engine`: print the published status once.
pub fn run_engine(board: &BoardDescription, out: Out) -> Result<Answer, String> {
    let block = published()?;
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64);
    check_live(&block, now_ms)?;
    let active = active(board).ok();
    let status = status_json(board, active.as_ref(), &block);
    if !out.json {
        print_status(&status, &block, out);
    }
    Ok(Answer::ok(status))
}

fn print_status(status: &Value, block: &StatusBlock, out: Out) {
    let text = |value: &Value| value.as_str().unwrap_or("-").to_string();
    out.line(format!("{}: engine {}", text(&status["board"]), text(&status["state"])));
    if !block.message().is_empty() {
        out.line(format!("message: {}", block.message()));
    }
    out.line(match (status["configuration"].as_str(), &status["configuration_loaded"]) {
        (None, _) => "configuration: the active one cannot be read".to_string(),
        (Some(name), Value::Bool(true)) => format!("configuration: {name}"),
        (Some(name), _) => format!("configuration: {name} (the engine does not run it as stored)"),
    });
    out.line(format!("CPU {}  GPU {}", degrees(block.cpu_package), degrees(block.gpu_core)));
    for (name, value) in block.sensors() {
        out.line(format!("{name}: {}", degrees(value)));
    }
    out.line("");
    out.line("idx  header         profile                            RPM  applied  state");
    for header in status["headers"].as_array().into_iter().flatten() {
        let state = match (&header["held"], &header["restarting"], &header["controlled"]) {
            (Value::Bool(true), ..) => "held",
            (_, Value::Bool(true), _) => "full speed after a hold",
            (.., Value::Bool(true)) => "curve",
            _ => "not controlled",
        };
        let duty = header["applied_duty"].as_f64().map_or("-".into(), |duty| format!("{duty:.0}%"));
        let rpm = header["rpm"].as_u64().map_or("-".into(), |rpm| rpm.to_string());
        out.line(format!("{:<4} {:<14} {:<32} {rpm:>5}  {duty:>7}  {state}", header["index"], text(&header["name"]), text(&header["profile"])));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use fanctl_core::status::HELD;

    #[test]
    fn names_come_from_the_configuration_only_while_the_engine_runs_it() {
        let active = (Name::default(), Config::example());
        let mut block = StatusBlock { state: EngineState::Running as u32, cpu_package: 51.64, ..StatusBlock::default() };
        block.config_revision = named_revision(active.1.revision(), active.0.as_str());
        let channel = &mut block.channels[2];
        (channel.controlled, channel.identify, channel.rpm, channel.rpm_valid, channel.applied_duty) = (1, HELD, 812, 1, 40.0);
        let status = status_json(BOARD, Some(&active), &block);
        assert_eq!((&status["state"], &status["configuration"], &status["configuration_loaded"]), (&json!("running"), &json!("Default"), &json!(true)));
        assert_eq!((&status["cpu"], &status["gpu"]), (&json!(51.6), &Value::Null));
        assert_eq!(status["headers"].as_array().unwrap().len(), BOARD.headers.len());
        let header = &status["headers"][2];
        assert_eq!((&header["fan"], &header["profile"]), (&json!(active.1.channels[2].name), &json!(active.1.profile_for(&active.1.channels[2]))));
        assert_eq!((&header["held"], &header["rpm"], &header["applied_duty"]), (&json!(true), &json!(812), &json!(40.0)));
        assert_eq!((&status["headers"][0]["rpm"], &status["headers"][0]["controlled"]), (&Value::Null, &json!(false)));
        // An engine from before the name was published reports the settings alone.
        block.config_revision = active.1.revision();
        assert!(runs(&block, &active.0, &active.1));
        // Another configuration, or none that can be read: no name is claimed.
        block.config_revision ^= 1;
        let status = status_json(BOARD, Some(&active), &block);
        assert_eq!((&status["configuration"], &status["configuration_loaded"]), (&json!("Default"), &json!(false)));
        assert_eq!((&status["headers"][2]["fan"], &status["headers"][2]["profile"]), (&Value::Null, &Value::Null));
        assert_eq!(status_json(BOARD, None, &block)["configuration"], Value::Null);
    }

    #[test]
    fn a_stopped_or_silent_engine_is_not_running() {
        let mut block = StatusBlock { state: EngineState::Paused as u32, unix_ms: 100_000, ..StatusBlock::default() };
        assert_eq!(check_live(&block, 100_000 + STALE_MS), Ok(()));
        assert!(check_live(&block, 100_001 + STALE_MS).unwrap_err().contains("15 s old"));
        block.state = EngineState::Stopped as u32;
        block.set_message("Stopped from the tray");
        assert_eq!(check_live(&block, 100_000).unwrap_err(), "the mdfan engine is not running. Its last message: Stopped from the tray");
    }
}
