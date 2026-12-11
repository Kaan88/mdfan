//! `mdfan`: the fan control window. One host window over the config in
//! `%APPDATA%\mdfan\config.toml` and the engine's shared status block. `--demo` feeds the same
//! window from an in-process fake engine, so it runs without the engine. `--seconds N` closes the
//! window after N seconds (a smoke run). The process exits when the window closes.
//!
//! Nothing here touches hardware: the window reads the engine's status block and posts it three
//! messages; reading the sensors and writing the fans is the engine's.

mod app;
mod demo;
mod engine;
mod logic;
mod relaunch;
#[cfg(test)]
mod shots;
mod shm;
mod update;
mod window_settings;

use fanctl_core::config::{Config, config_path};
use mdshared_ui::host;

use crate::app::{FanApp, host_config};
use crate::logic::{BuiltIn, expand_channels};
use crate::shm::{ShmStatus, StatusSource};

/// What the startup found, shown in the footer.
struct Loaded {
    config: Config,
    fresh: bool,
    error: Option<String>,
}

/// `config_path()`, read: a missing file is the built-in balanced default ("not saved yet"); a
/// file that does not parse is the default too, with the error shown, and the file itself is
/// left alone.
fn load() -> Loaded {
    let balanced = || Config::balanced();
    let Some(path) = config_path() else {
        return Loaded { config: balanced(), fresh: true, error: None };
    };
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Loaded { config: balanced(), fresh: true, error: None }
        }
        Err(e) => Loaded {
            config: balanced(),
            fresh: false,
            error: Some(format!("reading {} failed: {e}", path.display())),
        },
        Ok(text) => match Config::from_toml(&text) {
            Ok(config) => Loaded { config, fresh: false, error: None },
            Err(e) => Loaded {
                config: balanced(),
                fresh: false,
                error: Some(format!("{} did not parse: {e}", path.display())),
            },
        },
    }
}

/// The command line: `--demo`, `--demo-missing cpu|gpu` (the demo loses that reading), and
/// `--seconds N`.
struct Args {
    demo: bool,
    missing: Option<BuiltIn>,
    seconds: Option<u64>,
}

fn parse_args() -> Args {
    let mut args = Args { demo: false, missing: Option::None, seconds: None };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--demo" => args.demo = true,
            "--demo-missing" => match iter.next().as_deref() {
                Some("cpu") => args.missing = Some(BuiltIn::Cpu),
                Some("gpu") => args.missing = Some(BuiltIn::Gpu),
                other => eprintln!("mdfan: --demo-missing takes cpu or gpu, not {other:?}"),
            },
            "--seconds" => args.seconds = iter.next().and_then(|s| s.parse().ok()),
            other => eprintln!("mdfan: unknown argument {other:?} (use --demo, --demo-missing <cpu|gpu>, --seconds N)"),
        }
    }
    args
}

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--relaunch-unelevated")) {
        if let Err(err) = relaunch::window() {
            eprintln!("mdfan: could not reopen the window through Explorer. {err}");
            std::process::exit(1);
        }
        return;
    }
    let args = parse_args();
    let loaded = load();
    let config = Config {
        channels: expand_channels(loaded.config.channels),
        ..loaded.config
    };
    let missing = args.missing.filter(|_| args.demo);

    let source: Box<dyn StatusSource> = if args.demo {
        match missing {
            Some(which) => Box::new(demo::DemoStatus::losing(config.clone(), Some(which), 6)),
            None => Box::new(demo::DemoStatus::new(config.clone())),
        }
    } else {
        Box::new(ShmStatus::new())
    };
    let app = FanApp::new(config, loaded.fresh, loaded.error, source, args.seconds)
        .with_window_settings(window_settings::path(), args.demo);

    let title = if args.demo { "mdfan (demo)" } else { "mdfan" };
    if let Err(e) = host::run(host_config(title), app) {
        eprintln!("mdfan: {e}");
        std::process::exit(1);
    }
}
