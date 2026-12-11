//! `fanctl`: the fan control UI. One host window over the config in
//! `%APPDATA%\fanctl\config.toml` and the engine's shared status block. `--demo` feeds the
//! same window from an in-process fake status block, so the UI runs without the engine.
//! `--seconds N` closes the window after N seconds (a smoke run). The process exits when the
//! window closes.

mod app;
mod demo;
mod logic;
#[cfg(test)]
mod shots;
mod shm;

use fanctl_core::config::{Config, config_path};
use mdshared_ui::host;

use crate::logic::{expand_channels};
use crate::app::{FanApp, host_config};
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

fn main() {
    let mut demo = false;
    let mut seconds: Option<u64> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--demo" => demo = true,
            "--seconds" => seconds = args.next().and_then(|s| s.parse().ok()),
            other => eprintln!("fanctl: unknown argument {other:?} (use --demo, --seconds N)"),
        }
    }

    let loaded = load();
    let config = Loaded {
        config: Config {
            channels: expand_channels(loaded.config.channels),
            ..loaded.config
        },
        fresh: loaded.fresh,
        error: loaded.error,
    };

    let source: Box<dyn StatusSource> = if demo {
        Box::new(demo::DemoStatus::new(config.config.clone()))
    } else {
        Box::new(ShmStatus::new())
    };
    let app = FanApp::new(config.config, config.fresh, config.error, source, seconds)
        .with_place(mdshared_app::settings::default_settings_path("fanctl"));

    let title = if demo { "fanctl (demo)" } else { "fanctl" };
    if let Err(e) = host::run(host_config(title), app) {
        eprintln!("fanctl: {e}");
        std::process::exit(1);
    }
}
