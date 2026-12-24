//! `calibrate`: measures what a fan does at each duty, through holds the running mdfan engine
//! keeps (`fanctl_core::calibration`), and stores the result beside the configurations.
//!
//! Like `hold`, it reads and writes no hardware itself and needs no elevation.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use fanctl_core::board::BoardDescription;
use fanctl_core::calibration::{Calibrations, Fan, Next, Run};
use fanctl_core::config::Config;
use fanctl_core::configurations::Configurations;
use fanctl_core::status::StatusBlock;
use serde_json::{Value, json};

use crate::CTRL_C_PRESSED;
use crate::engine::active;
use crate::hold::{Session, line, parse_index};
use crate::report::{Answer, Out};

const USAGE: &str = "usage: fanctl-poc calibrate <idx>|all [--json]";
/// How long the first status of the engine is waited for.
pub const FIRST_STATUS: Duration = Duration::from_secs(8);

/// Which headers to calibrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    One(usize),
    /// Every header the engine controls that reports a speed.
    All,
}

/// Parse and validate `calibrate <idx>|all`.
pub fn parse_calibrate_args(args: &[String], board: &BoardDescription) -> Result<Selection, String> {
    match args {
        [one] if one == "all" => Ok(Selection::All),
        [one] => parse_index(one, board, USAGE).map(Selection::One),
        _ => Err(USAGE.into()),
    }
}

/// The configuration the engine runs, for each header's speed signal and pump role. `None`
/// when it cannot be read: the board's own description is used then.
fn active_config(board: &BoardDescription) -> Option<Config> {
    active(board).ok().map(|(_, config)| config)
}

/// The headers `selection` names, with the reason a header named alone cannot be measured.
pub fn headers_to_measure(selection: Selection, board: &BoardDescription, config: Option<&Config>, block: &StatusBlock) -> Result<Vec<usize>, String> {
    let channel = |index: usize| config.and_then(|config| config.channels.iter().find(|channel| usize::from(channel.index) == index));
    match selection {
        Selection::One(index) => Ok(vec![index]),
        Selection::All => {
            let indices: Vec<usize> = (0..board.headers.len())
                .filter(|&index| block.channels[index].controlled == 1 && board.headers[index].has_speed_signal(channel(index)))
                .collect();
            if indices.is_empty() {
                Err("the engine controls no header that reports a speed, so there is nothing to calibrate.".into())
            } else {
                Ok(indices)
            }
        }
    }
}

/// What a calibration found, in one line.
pub fn summary(fan: &Fan) -> String {
    let start = match fan.start_duty {
        Some(duty) => format!("starts at {duty}%"),
        None if fan.min_duty > 0 => "never run slower".into(),
        None => "turns at 0%".into(),
    };
    format!("{}: top speed {} rpm, runs from {}% ({} rpm), {start}.", fan.header, fan.max_rpm, fan.min_duty, fan.min_rpm)
}

/// What a calibration found, as JSON.
pub fn fan_json(fan: &Fan) -> Value {
    json!({
        "index": fan.index,
        "header": fan.header,
        "max_rpm": fan.max_rpm,
        "min_duty": fan.min_duty,
        "min_rpm": fan.min_rpm,
        "stops": fan.stops,
        "start_duty": fan.start_duty,
        "table": fan.table.iter().map(|(duty, rpm)| json!({ "duty": duty, "rpm": rpm })).collect::<Vec<_>>(),
        "unix_s": fan.unix_s,
    })
}

/// One header's run. `Ok(None)` when Ctrl+C ended it.
fn calibrate_one(session: &mut Session, board: &BoardDescription, config: Option<&Config>, index: usize, out: Out) -> Result<Option<Fan>, String> {
    let header = board.headers[index];
    let channel = config.and_then(|config| config.channels.iter().find(|channel| usize::from(channel.index) == index));
    let mut run = Run::new(index, header, channel)?;
    out.line(format!("Calibrating {} (index {index}). Ctrl+C ends it.", header.name));
    session.set(index, Some(run.duty()))?;
    let started = Instant::now();
    let outcome = loop {
        let block = match session.next_tick(None) {
            Ok(Some(block)) => block,
            Ok(None) => break Ok(None),
            Err(why) => break Err(why),
        };
        let next = run.tick(&block);
        out.line(format!("{}  {}", line(started.elapsed().as_secs(), header.name, &block, index), run.stage()));
        match next {
            Next::Hold(duty) => {
                if let Err(why) = session.set(index, Some(duty)) {
                    break Err(why);
                }
            }
            Next::Done(fan) => break Ok(Some(fan)),
            Next::Failed(why) => break Err(why),
        }
    };
    let interrupted = CTRL_C_PRESSED.swap(false, Ordering::Relaxed);
    if session.set(index, None).is_ok() && !session.released(&[index], |_| {}) {
        out.line(format!("{} still reports the hold. The engine ends it by itself within seconds.", header.name));
    }
    if interrupted {
        CTRL_C_PRESSED.store(true, Ordering::Relaxed);
    }
    outcome
}

/// `calibrate`: one run per header, each stored as soon as it is done.
pub fn run_calibrate(board: &BoardDescription, selection: Selection, out: Out) -> Result<Answer, String> {
    let mut session = Session::open()?;
    let config = active_config(board);
    let block = session.next_tick(Some(Instant::now() + FIRST_STATUS))?
        .ok_or("the engine published no status in time.")?;
    let indices = headers_to_measure(selection, board, config.as_ref(), &block)?;
    let root = Configurations::for_user().map_err(|error| error.to_string())?.root().to_path_buf();
    let mut stored = Calibrations::load(&root, board).map_err(|error| format!("the stored calibrations could not be read: {error}"))?;
    out.line("A run takes about two minutes a fan: full speed, down in steps until it stops, then up until it starts.");
    out.line("Keep the PC idle. The fan's curve is off meanwhile; the engine ends the run at 100 °C.");
    let mut fans = Vec::new();
    let mut failed = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut interrupted = false;
    for index in indices {
        match calibrate_one(&mut session, board, config.as_ref(), index, out) {
            Ok(Some(fan)) => {
                out.line(summary(&fan));
                fans.push(fan_json(&fan));
                stored.set(fan);
                if let Err(error) = stored.save(&root) {
                    let why = format!("the calibration could not be stored: {error}");
                    out.error(&why);
                    errors.push(why);
                    break;
                }
            }
            Ok(None) => {
                let why = format!("Stopped. {} is not measured.", board.headers[index].name);
                out.line(&why);
                errors.push(why);
                interrupted = true;
                break;
            }
            Err(why) => {
                out.error(&why);
                failed.push(json!({ "index": index, "header": board.headers[index].name, "error": why }));
                errors.push(why);
            }
        }
    }
    let data = json!({ "fans": fans, "failed": failed, "interrupted": interrupted });
    Ok(if errors.is_empty() { Answer::ok(data) } else { Answer::failed(errors.join(" "), data) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as TEST_BOARD;

    fn parse(args: &[&str]) -> Result<Selection, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse_calibrate_args(&args, TEST_BOARD)
    }

    #[test]
    fn calibrate_arguments() {
        assert_eq!(parse(&["all"]), Ok(Selection::All));
        assert_eq!(parse(&["0"]), Ok(Selection::One(0)));
        assert_eq!(parse(&["7"]), Ok(Selection::One(7)));
        for bad in [&[][..], &["8"], &["x"], &["all", "2"], &["2", "all"], &["-1"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn all_means_the_controlled_headers_that_report_a_speed() {
        let config = Config::example();
        let mut block = StatusBlock::default();
        // The example leaves some headers to the BIOS and marks SYS_FAN2 as having no tach.
        for channel in &config.channels {
            block.channels[usize::from(channel.index)].controlled = u8::from(config.profile_for(channel).is_some());
        }
        let no_tach = config.channels.iter().find(|channel| !channel.tach).map(|channel| usize::from(channel.index)).unwrap();
        assert_eq!(block.channels[no_tach].controlled, 1, "the example drives its header without a tach");
        let all = headers_to_measure(Selection::All, TEST_BOARD, Some(&config), &block).unwrap();
        assert!(!all.is_empty() && !all.contains(&no_tach), "{all:?}");
        assert!(all.iter().all(|&index| block.channels[index].controlled == 1));
        // Without the configuration every controlled header with a tach pin counts.
        assert!(headers_to_measure(Selection::All, TEST_BOARD, None, &block).unwrap().contains(&no_tach));
        // One header is taken as named: its run says why it cannot be measured.
        assert_eq!(headers_to_measure(Selection::One(no_tach), TEST_BOARD, Some(&config), &block), Ok(vec![no_tach]));
        let none = StatusBlock::default();
        assert!(headers_to_measure(Selection::All, TEST_BOARD, Some(&config), &none).unwrap_err().contains("nothing to calibrate"));
    }

    #[test]
    fn a_summary_names_what_was_found() {
        let fan = Fan { index: 2, header: "SYS_FAN1".into(), max_rpm: 1500, min_duty: 30, min_rpm: 610, stops: true, start_duty: Some(40),
            table: vec![(100, 1500), (30, 610)], unix_s: 0 };
        assert_eq!(summary(&fan), "SYS_FAN1: top speed 1500 rpm, runs from 30% (610 rpm), starts at 40%.");
        let pump = Fan { header: "PUMP_FAN".into(), min_duty: 50, stops: false, start_duty: None, ..fan.clone() };
        assert!(summary(&pump).ends_with("runs from 50% (610 rpm), never run slower."));
        let always = Fan { min_duty: 0, stops: false, start_duty: None, ..fan };
        assert!(summary(&always).ends_with("turns at 0%."));
    }
}
