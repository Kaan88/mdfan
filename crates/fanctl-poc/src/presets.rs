//! `presets`: Silent, Balanced and Cool built from the active configuration, the calibrations
//! and the cooling maps (`fanctl_core::generator`). `--save` stores them as new configurations;
//! which configuration is active never changes here.

use std::io;

use fanctl_core::board::BoardDescription;
use fanctl_core::calibration::Calibrations;
use fanctl_core::config::Config;
use fanctl_core::configurations::{Configurations, MAX_NAMED, Name};
use fanctl_core::cooling_map::Maps;
use fanctl_core::generator::{Preset, generate};
use serde_json::{Value, json};

use crate::engine::active;
use crate::report::{Answer, Out, degrees, tenth};

/// The numbers tried for a free name: "Silent", "Silent 2" and so on.
const NAMES: usize = 99;

/// Parse `presets [--save]`. The answer is whether to store them.
pub fn parse_presets_args(args: &[String]) -> Result<bool, String> {
    match args {
        [] => Ok(false),
        [one] if one == "--save" => Ok(true),
        _ => Err("usage: fanctl-poc presets [--save] [--json]".into()),
    }
}

/// Stores `config` under `base`, or under the first free "`base` 2", "`base` 3" and so on.
/// Never replaces a file.
pub fn save_new(configurations: &Configurations, base: &str, config: &Config) -> Result<Name, String> {
    let failed = |error: io::Error| format!("{base} could not be stored: {error}");
    for number in 1..=NAMES {
        let name = if number == 1 { base.to_string() } else { format!("{base} {number}") };
        let name = Name::parse(&name).map_err(failed)?;
        // `create` refuses the names `list` shows. A link or a folder there is not shown.
        if configurations.path(&name).symlink_metadata().is_ok() {
            continue;
        }
        match configurations.create(&name, config) {
            Ok(()) => return Ok(name),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(error)),
        }
    }
    Err(format!("{base} could not be stored: every name up to {base} {NAMES} is taken"))
}

/// Why `wanted` more configurations cannot be stored.
fn no_room(configurations: &Configurations, wanted: usize) -> Option<String> {
    match configurations.list() {
        Ok(names) if names.len() + wanted <= MAX_NAMED => None,
        Ok(names) => Some(format!("nothing is stored: there are {} configurations, and mdfan keeps {MAX_NAMED} at most. Delete some first.", names.len())),
        Err(error) => Some(format!("nothing is stored: the configurations could not be listed: {error}")),
    }
}

/// One preset as JSON. `saved_as` is the name it was stored under, if it was.
pub fn preset_json(preset: &Preset, saved_as: Option<&Name>) -> Value {
    json!({
        "style": preset.style.name(),
        "notes": preset.notes,
        "expected": preset.expected.iter().map(|expected| json!({
            "load": expected.load,
            "cpu": tenth(expected.cpu),
            "gpu": expected.gpu.and_then(tenth),
            "duty": tenth(expected.duty),
        })).collect::<Vec<_>>(),
        "toml": preset.config.to_toml(),
        "saved_as": saved_as.map(Name::as_str),
    })
}

fn print_preset(preset: &Preset, saved_as: Option<&Name>, out: Out) {
    out.line(format!("== {} ==", preset.style.name()));
    for note in &preset.notes {
        out.line(format!("- {note}"));
    }
    for expected in &preset.expected {
        out.line(format!("{}: CPU {}, GPU {}, fans at {:.0}% on average", expected.load, degrees(expected.cpu),
            degrees(expected.gpu.unwrap_or(f32::NAN)), expected.duty));
    }
    if let Some(name) = saved_as {
        out.line(format!("Stored as {name}."));
    }
    out.line("");
    out.line(preset.config.to_toml());
}

/// `presets`: generate, store with `--save`, and print each.
pub fn run_presets(board: &BoardDescription, save: bool, out: Out) -> Result<Answer, String> {
    let configurations = Configurations::for_user().map_err(|error| error.to_string())?;
    let root = configurations.root();
    let (name, config) = active(board)?;
    let calibrations = Calibrations::load(root, board).map_err(|error| format!("the stored calibrations could not be read: {error}"))?;
    let maps = Maps::load(root, board).map_err(|error| format!("the stored cooling maps could not be read: {error}"))?;
    let presets = generate(board, &config, &calibrations, &maps)?;
    let mut answers = Vec::with_capacity(presets.len());
    // All of them or none.
    let mut error = if save { no_room(&configurations, presets.len()) } else { None };
    for preset in &presets {
        let mut saved_as = None;
        if save && error.is_none() {
            match save_new(&configurations, preset.style.name(), &preset.config) {
                Ok(name) => saved_as = Some(name),
                Err(why) => error = Some(why),
            }
        }
        if !out.json {
            print_preset(preset, saved_as.as_ref(), out);
        }
        answers.push(preset_json(preset, saved_as.as_ref()));
    }
    let data = json!({ "configuration": name.as_str(), "presets": answers });
    Ok(match error {
        None => Answer::ok(data),
        Some(error) => {
            out.error(&error);
            Answer::failed(error, data)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_arguments() {
        let parse = |args: &[&str]| parse_presets_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        assert_eq!((parse(&[]), parse(&["--save"])), (Ok(false), Ok(true)));
        assert!(parse(&["Silent"]).is_err() && parse(&["--save", "--save"]).is_err());
    }

    #[test]
    fn a_preset_takes_a_free_name_and_switches_nothing() {
        let dir = std::env::temp_dir().join(format!("mdfan-poc-presets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let configurations = Configurations::new(dir.clone());
        configurations.initialize(&Config::example()).unwrap();
        let save = |base: &str| save_new(&configurations, base, &Config::generic()).map(|name| name.to_string());
        assert_eq!(save("Silent"), Ok("Silent".into()));
        assert_eq!(save("Silent"), Ok("Silent 2".into()));
        assert_eq!(save("SILENT"), Ok("SILENT 3".into()), "names differ by more than case");
        // A folder in the way is not a configuration, and is left alone.
        let folder = configurations.path(&Name::parse("Silent 4").unwrap());
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(save("Silent"), Ok("Silent 5".into()));
        assert!(folder.is_dir());
        assert_eq!(save("Default"), Ok("Default 2".into()));
        assert_eq!(configurations.active().unwrap(), Name::default());
        assert_eq!(configurations.load(&Name::default(), None).unwrap(), Config::example());
        assert!(save("a/b").is_err());
        let room = MAX_NAMED - configurations.list().unwrap().len();
        assert_eq!(no_room(&configurations, room), None);
        assert!(no_room(&configurations, room + 1).unwrap().starts_with("nothing is stored"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
