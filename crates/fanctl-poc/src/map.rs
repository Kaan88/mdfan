//! `map` and `maps`: where the temperatures settle at each fan speed under a load the caller
//! keeps running, measured through holds of the running mdfan engine
//! (`fanctl_core::cooling_map`), and the maps stored beside the configurations.
//!
//! Like `hold`, it reads and writes no hardware itself and needs no elevation. It never starts
//! a load.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fanctl_core::board::BoardDescription;
use fanctl_core::calibration::Calibrations;
use fanctl_core::config::{CHANNEL_COUNT, MAX_NAME_LEN};
use fanctl_core::configurations::Configurations;
use fanctl_core::cooling_map::{DEFAULT_LIMIT_C, GroupMap, LoadMap, Maps, Next, Plan, REFERENCE, Run};
use serde_json::{Value, json};

use crate::calibrate::FIRST_STATUS;
use crate::engine::running;
use crate::hold::Session;
use crate::report::{Answer, Out, degrees, tenth};
use crate::{CTRL_C_PRESSED, RESTORE_DONE};

/// The limits `--limit` takes, in °C. The engine ends every hold at 100 °C.
const MIN_LIMIT_C: f32 = 50.0;
const MAX_LIMIT_C: f32 = 99.0;
/// A run takes long, so its progress is printed on a new stage and this often in between.
const PROGRESS_EVERY: Duration = Duration::from_secs(15);

/// Parsed `map` request (already validated).
#[derive(Debug, Clone, PartialEq)]
pub struct MapRequest {
    pub load: String,
    pub limit_c: f32,
}

/// Parse and validate `map <load name> [--limit <°C>]`.
pub fn parse_map_args(args: &[String]) -> Result<MapRequest, String> {
    let usage = "usage: fanctl-poc map <load name> [--limit <°C>] [--json]  \
                 (limit 50-99, default 90; put a name with spaces in quotes)";
    let (load, rest) = match args {
        [load, rest @ ..] if !load.starts_with("--") => (load.trim(), rest),
        _ => return Err(usage.into()),
    };
    if load.is_empty() || load.len() > MAX_NAME_LEN || load.chars().any(char::is_control) {
        return Err(format!("invalid load name {load:?}: it must be 1 to {MAX_NAME_LEN} bytes long, without control characters. {usage}"));
    }
    let limit = match rest {
        [] => return Ok(MapRequest { load: load.into(), limit_c: DEFAULT_LIMIT_C }),
        [one] if one.starts_with("--limit=") => &one["--limit=".len()..],
        [flag, value] if flag == "--limit" => value.as_str(),
        [flag] if flag == "--limit" => return Err(format!("--limit needs a value in °C: {usage}")),
        [other, ..] => return Err(format!("unexpected argument {other:?}: {usage}")),
    };
    let limit_c = limit.parse::<f32>().ok().filter(|limit| (MIN_LIMIT_C..=MAX_LIMIT_C).contains(limit))
        .ok_or_else(|| format!("invalid limit {limit:?}: must be {MIN_LIMIT_C} to {MAX_LIMIT_C} °C. {usage}"))?;
    Ok(MapRequest { load: load.into(), limit_c })
}

/// While it lives, closing the terminal waits a few seconds for the run to end its holds and
/// store what it has (see the console control handler).
struct Unfinished;

impl Unfinished {
    fn new() -> Self {
        RESTORE_DONE.store(false, Ordering::Relaxed);
        Self
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        RESTORE_DONE.store(true, Ordering::Relaxed);
    }
}

/// How a run ended.
enum End {
    Done(LoadMap),
    Interrupted,
    Failed(String),
}

/// Asks for exactly these holds, noting every header held so far.
fn ask(session: &mut Session, holds: &[Option<u8>; CHANNEL_COUNT], held: &mut [bool; CHANNEL_COUNT]) -> Result<(), String> {
    for (index, &duty) in holds.iter().enumerate() {
        held[index] |= duty.is_some();
        session.set(index, duty)?;
    }
    Ok(())
}

/// Feeds the run every engine tick until it ends. The holds are still up afterwards.
fn drive(session: &mut Session, run: &mut Run, held: &mut [bool; CHANNEL_COUNT], out: Out) -> End {
    let started = Instant::now();
    let mut said: Option<(String, Instant)> = None;
    if let Err(why) = ask(session, &run.holds(), held) {
        return End::Failed(why);
    }
    loop {
        let block = match session.next_tick(None) {
            Ok(Some(block)) => block,
            Ok(None) => return End::Interrupted,
            Err(why) => return End::Failed(why),
        };
        let holds = match run.tick(&block) {
            Next::Hold(holds) => holds,
            Next::Done(map) => return End::Done(map),
            Next::Failed(why) => return End::Failed(why),
        };
        if let Err(why) = ask(session, &holds, held) {
            return End::Failed(why);
        }
        let stage = run.stage();
        if said.as_ref().is_none_or(|(last, at)| *last != stage || at.elapsed() >= PROGRESS_EVERY) {
            out.line(format!("t+{:>4}s  {:>3.0}%  {stage}  CPU {}  GPU {}", started.elapsed().as_secs(), run.progress() * 100.0,
                degrees(block.cpu_package), degrees(block.gpu_core)));
            said = Some((stage, Instant::now()));
        }
    }
}

/// Whether storing the partial map `new` in place of `earlier` would lose a group, or duties
/// read for one.
pub fn loses_readings(earlier: &LoadMap, new: &LoadMap) -> bool {
    earlier.groups.iter().any(|group| !new.groups.iter().any(|other| other.headers == group.headers && other.readings.len() >= group.readings.len()))
}

/// Stores `map` among the maps as they are now: another program may have stored one during the
/// run. False when a partial map gives way to an earlier one of its load that says more.
pub fn store(root: &Path, board: &BoardDescription, map: &LoadMap, partial: bool) -> Result<bool, String> {
    let mut stored = false;
    Maps::update(root, board, |maps| {
        stored = !partial || !maps.get(&map.load).is_some_and(|earlier| loses_readings(earlier, map));
        if stored {
            maps.set(map.clone());
        }
    }).map_err(|error| format!("the map could not be stored: {error}"))?;
    Ok(stored)
}

/// `map`: one run over every group of fans the engine controls.
pub fn run_map(board: &BoardDescription, request: &MapRequest, out: Out) -> Result<Answer, String> {
    let mut session = Session::open()?;
    let root = Configurations::for_user().map_err(|error| error.to_string())?.root().to_path_buf();
    let calibrations = Calibrations::load(&root, board).map_err(|error| format!("the stored calibrations could not be read: {error}"))?;
    // Maps that cannot be read are found out before the run, not after it.
    Maps::load(&root, board).map_err(|error| format!("the stored cooling maps could not be read: {error}"))?;
    let block = session.next_tick(Some(Instant::now() + FIRST_STATUS))?
        .ok_or("the engine published no status in time.")?;
    let (_, config) = running(board, &block)?;
    let load = &request.load;
    let plan = Plan::for_config(load, board, &config, &calibrations, &block, request.limit_c)?;
    let planned = plan.groups.len();
    let mut run = Run::new(plan)?;
    out.line(format!("Mapping {load}: {planned} groups of fans, each stepped down from {REFERENCE}% until the temperatures settle."));
    out.line(format!("Keep the load running evenly until the end; this program does not start it. A group's steps end at {:.0} °C. Ctrl+C ends the run.",
        request.limit_c));

    let unfinished = Unfinished::new();
    let mut held = [false; CHANNEL_COUNT];
    let end = drive(&mut session, &mut run, &mut held, out);
    // The fans first, then the file.
    let asked = session.end_all();
    let interrupted = matches!(end, End::Interrupted);
    let (map, mut error) = match end {
        End::Done(map) => (Some(map), None),
        End::Interrupted => (run.partial(), Some("stopped before every group was mapped.".to_string())),
        End::Failed(why) => (run.partial(), Some(why)),
    };
    let partial = error.is_some() && map.is_some();
    let mut stored = false;
    let outcome = match &map {
        None => "No group was finished, so nothing is stored. Earlier maps are unchanged.".to_string(),
        Some(map) => match store(&root, board, map, partial) {
            Ok(true) if partial => {
                stored = true;
                format!("Stored a partial map: {} of {planned} groups.", map.groups.len())
            }
            Ok(true) => {
                stored = true;
                format!("Stored the map of {load}.")
            }
            Ok(false) => format!("Not stored: only {} of {planned} groups are mapped, and the earlier map of {load} has readings this one lacks. It is kept.",
                map.groups.len()),
            Err(why) => {
                error = Some(error.map_or_else(|| why.clone(), |error| format!("{error} {why}")));
                "Nothing is stored. Earlier maps are unchanged.".into()
            }
        },
    };
    drop(unfinished);

    // Ctrl+C ended the run, not the wish to see the holds end.
    CTRL_C_PRESSED.store(false, Ordering::Relaxed);
    let indices: Vec<usize> = (0..CHANNEL_COUNT).filter(|&index| held[index]).collect();
    let released = asked && session.released(&indices, |_| {});
    if !released {
        let why = "the engine does not confirm the end of every hold. It ends them by itself within seconds.";
        error = Some(error.map_or_else(|| why.to_string(), |error| format!("{error} {why}")));
    }
    for group in map.iter().flat_map(|map| &map.groups) {
        out.line(group_line(group));
    }
    let data = json!({
        "load": load,
        "limit_c": tenth(request.limit_c),
        "groups_planned": planned,
        "partial": partial,
        "stored": stored,
        "interrupted": interrupted,
        "released": released,
        "map": map.as_ref().map(map_json),
    });
    Ok(match error {
        None => {
            out.line(outcome);
            Answer::ok(data)
        }
        Some(error) => {
            let error = format!("{error} {outcome}");
            out.error(&error);
            Answer::failed(error, data)
        }
    })
}

/// A map as JSON, with each group's effect.
pub fn map_json(map: &LoadMap) -> Value {
    let groups: Vec<Value> = map.groups.iter().map(|group| json!({
        "name": group.name,
        "headers": group.headers,
        "limited": group.limited,
        "effect": group.effect().map(|effect| json!({
            "cpu_rise": tenth(effect.cpu_rise),
            "gpu_rise": effect.gpu_rise.and_then(tenth),
            "knee": effect.knee,
        })),
        "readings": group.readings.iter().map(|reading| json!({
            "duty": reading.duty,
            "cpu": tenth(reading.cpu),
            "gpu": reading.gpu.and_then(tenth),
            "rpm": reading.rpm,
            "settled": reading.settled,
            "seconds": reading.seconds,
        })).collect::<Vec<_>>(),
    })).collect();
    json!({ "load": map.load, "unix_s": map.unix_s, "limit_c": tenth(map.limit_c), "groups": groups })
}

/// What a group's speed did, in one line.
pub fn group_line(group: &GroupMap) -> String {
    let limited = if group.limited { " The limit ended its steps." } else { "" };
    let (Some(effect), Some(lowest)) = (group.effect(), group.readings.last()) else {
        return format!("{}: no duty below {REFERENCE}% was read.{limited}", group.name);
    };
    let gpu = effect.gpu_rise.map_or(String::new(), |rise| format!(", GPU {rise:+.1} °C"));
    let help = if effect.knee >= REFERENCE { "Speed helps up to full duty.".into() } else { format!("More speed than {}% did not help.", effect.knee) };
    format!("{}: at {}% instead of {REFERENCE}%, CPU {:+.1} °C{gpu}. {help}{limited}", group.name, lowest.duty, effect.cpu_rise)
}

fn ago(seconds: u64) -> String {
    match seconds {
        0..3_600 => format!("{} min ago", seconds / 60),
        3_600..172_800 => format!("{} h ago", seconds / 3_600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// `maps`: the stored maps.
pub fn run_maps(board: &BoardDescription, out: Out) -> Result<Answer, String> {
    let configurations = Configurations::for_user().map_err(|error| error.to_string())?;
    let maps = Maps::load(configurations.root(), board).map_err(|error| format!("the stored cooling maps could not be read: {error}"))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    if maps.loads().is_empty() {
        out.line("No cooling map is stored. Measure one with fanctl-poc map.");
    }
    for map in maps.loads() {
        out.line(format!("{} ({}, limit {:.0} °C)", map.load, ago(now.saturating_sub(map.unix_s)), map.limit_c));
        for group in &map.groups {
            out.line(format!("  {}", group_line(group)));
        }
    }
    Ok(Answer::ok(json!({ "board": board.name, "maps": maps.loads().iter().map(map_json).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fanctl_core::board::MSI_MPG_Z790_CARBON_WIFI as BOARD;
    use fanctl_core::cooling_map::Reading;

    fn parse(args: &[&str]) -> Result<MapRequest, String> {
        parse_map_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn map_arguments() {
        let request = |load: &str, limit_c| Ok(MapRequest { load: load.into(), limit_c });
        assert_eq!(parse(&["CPU load"]), request("CPU load", DEFAULT_LIMIT_C));
        assert_eq!(parse(&["  Rust build ", "--limit", "99"]), request("Rust build", 99.0));
        assert_eq!(parse(&["x", "--limit=50"]), request("x", 50.0));
        // The limit is in bytes: a name of 31 letters fits, 16 of two bytes each do not.
        assert!(parse(&[&"a".repeat(31)]).is_ok());
        for bad in [&[][..], &[""], &["  "], &["--limit", "80"], &["x", "--limit"], &["x", "80"], &["x", "--limit", "99.5"], &["x", "--limit=49"],
            &["x", "--limit", "NaN"], &["x", "--limit", "hot"], &["x", "--limit", "80", "90"], &["a\nb"]] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse(&[&"a".repeat(32)]).is_err());
        assert!(parse(&[&"é".repeat(16)]).is_err());
    }

    fn reading(duty: u8, cpu: f32) -> Reading {
        Reading { duty, cpu, gpu: Some(48.24), rpm: Some(900), settled: true, seconds: 95 }
    }

    fn group(name: &str, header: u8, readings: Vec<Reading>) -> GroupMap {
        GroupMap { name: name.into(), headers: vec![header], readings, limited: false }
    }

    fn map(load: &str, unix_s: u64, headers: &[u8]) -> LoadMap {
        let groups = headers.iter().map(|&header| group("Fan", header, vec![reading(100, 60.0), reading(50, 63.0)])).collect();
        LoadMap { load: load.into(), unix_s, limit_c: 90.0, groups }
    }

    #[test]
    fn a_partial_map_never_replaces_a_fuller_one() {
        let dir = std::env::temp_dir().join(format!("mdfan-poc-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let at = |load: &str| Maps::load(&dir, BOARD).unwrap().get(load).map(|map| map.unix_s);
        assert_eq!(store(&dir, BOARD, &map("CPU load", 1, &[0]), true), Ok(true), "better than none");
        assert_eq!(store(&dir, BOARD, &map("CPU load", 2, &[0, 2]), true), Ok(true));
        assert_eq!(store(&dir, BOARD, &map("CPU load", 3, &[0]), true), Ok(false));
        let mut shallow = map("CPU load", 3, &[0, 2]);
        shallow.groups[1].readings.truncate(1);
        assert_eq!(store(&dir, BOARD, &shallow, true), Ok(false), "as many groups, but one without its lower duties");
        assert_eq!(store(&dir, BOARD, &map("Rust build", 4, &[0]), true), Ok(true));
        assert_eq!((at("CPU load"), at("Rust build")), (Some(2), Some(4)));
        // A finished run counts whatever it covers: the fans may have changed.
        assert_eq!(store(&dir, BOARD, &map("CPU load", 5, &[0]), false), Ok(true));
        assert_eq!((at("CPU load"), at("Rust build")), (Some(5), Some(4)));
        std::fs::write(dir.join(fanctl_core::cooling_map::FILE), "not json").unwrap();
        assert!(store(&dir, BOARD, &map("CPU load", 6, &[0]), false).unwrap_err().starts_with("the map could not be stored"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_map_says_what_each_group_does() {
        let useful = group("CPU fan", 0, vec![reading(100, 60.0), reading(60, 64.04)]);
        assert_eq!(group_line(&useful), "CPU fan: at 60% instead of 100%, CPU +4.0 °C, GPU +0.0 °C. Speed helps up to full duty.");
        let useless = GroupMap { limited: true, ..group("Top", 4, vec![reading(100, 60.0), reading(40, 60.5)]) };
        assert_eq!(group_line(&useless), "Top: at 40% instead of 100%, CPU +0.5 °C, GPU +0.0 °C. More speed than 40% did not help. The limit ended its steps.");
        let hot = GroupMap { limited: true, ..group("Rear", 2, vec![reading(100, 96.0)]) };
        assert_eq!(group_line(&hot), "Rear: no duty below 100% was read. The limit ended its steps.");
        let json = map_json(&LoadMap { groups: vec![useful, hot], ..map("CPU load", 5, &[]) });
        assert_eq!(json["groups"][0]["effect"], json!({ "cpu_rise": 4.0, "gpu_rise": 0.0, "knee": 100 }));
        assert_eq!(json["groups"][0]["readings"][1], json!({ "duty": 60, "cpu": 64.0, "gpu": 48.2, "rpm": 900, "settled": true, "seconds": 95 }));
        assert_eq!(json["groups"][1]["effect"], Value::Null);
        assert_eq!((ago(59), ago(7_200), ago(200_000)), ("0 min ago".into(), "2 h ago".into(), "2 days ago".into()));
    }
}
