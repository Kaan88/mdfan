#![cfg_attr(not(test), windows_subsystem = "windows")]
//! `mdfan`: the fan control window. One host window over the config in
//! `%APPDATA%\mdfan\configs` and the engine's shared status block. `--demo` feeds the same
//! window from an in-process fake engine, so it runs without the engine. `--seconds N` closes
//! the window after N seconds (a smoke run). The process exits when the window closes.
//!
//! A Windows GUI program (no console). Startup errors use a message box. One main window
//! per kind: a second start raises the one that is open
//! (`single`) and exits; the demo has a mutex of its own and may run beside the real window.
//!
//! Nothing here touches hardware: the window reads the engine's status block and posts it three
//! messages; reading the sensors and writing the fans is the engine's.

mod app;
mod demo;
mod engine;
mod logic;
mod pawnio;
mod relaunch;
#[cfg(test)]
mod shots;
mod shm;
mod single;
mod update;
mod window_settings;
mod wizard;

use std::ptr;

use fanctl_core::board::{BoardIdentity, MSI_MPG_Z790_CARBON_WIFI as DEMO_BOARD};
use fanctl_core::config::Config;
use fanctl_core::configurations::{Configurations, Name};
use fanctl_core::control::{CHECK_UPDATE_ARG, DEMO_WINDOW_MUTEX, SHOW_UPDATE_ARG, WINDOW_MUTEX, WINDOW_TITLE};
use mdshared_ui::host;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW,
};

use crate::app::{FanApp, host_config};
use crate::logic::BuiltIn;
use crate::shm::{ShmStatus, StatusSource};

/// What the startup found, shown in the footer.
struct Loaded {
    bytes: Option<Vec<u8>>,
    config: Config,
    name: Name,
    error: Option<String>,
}

/// Read and validate the saved config for this board, falling back to the same default as the engine.
fn load(board: &BoardIdentity, store: &std::io::Result<Configurations>) -> Loaded {
    let default = board.description.map_or_else(
        || Config { channels: Vec::new(), ..Config::generic() },
        Config::generic_for,
    );
    let mut name = Name::default();
    let mut bytes = None;
    let loaded = store.as_ref().map_err(|e| e.to_string()).and_then(|store| {
        store.initialize(&default).map_err(|e| format!("Could not initialize configurations: {e}"))?;
        name = store.active().map_err(|e| format!("active.txt: {e}"))?;
        bytes = Some(store.contents(&name).map_err(|e| format!("{name}.toml: {e}"))?);
        fanctl_core::configurations::parse_config(bytes.as_deref().unwrap(), board.description)
            .map_err(|e| format!("{name}.toml: {e}"))
    });
    match loaded {
        Ok(config) => Loaded { bytes, config, name, error: None },
        Err(error) => Loaded { bytes, config: default, name, error: Some(error) },
    }
}

/// Tells the user something without a console (a GUI program has none): a message box.
fn tell(text: &str, error: bool) {
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let caption: Vec<u16> = WINDOW_TITLE.encode_utf16().chain(std::iter::once(0)).collect();
    let style = MB_OK | MB_SETFOREGROUND | if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    // SAFETY: both strings are NUL-terminated.
    unsafe { MessageBoxW(ptr::null_mut(), text.as_ptr(), caption.as_ptr(), style) };
}

/// The command line: `--demo`, `--demo-missing cpu|gpu` (the demo loses that reading), and
/// `--seconds N`.
struct Args {
    demo: bool,
    missing: Option<BuiltIn>,
    seconds: Option<u64>,
    /// The tray opened this window for an update.
    show_update: bool,
}

fn parse_args() -> Args {
    let mut args = Args { demo: false, missing: Option::None, seconds: None, show_update: false };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--demo" => args.demo = true,
            SHOW_UPDATE_ARG => args.show_update = true,
            "--demo-missing" => match iter.next().as_deref() {
                Some("cpu") => args.missing = Some(BuiltIn::Cpu),
                Some("gpu") => args.missing = Some(BuiltIn::Gpu),
                other => tell(&format!("mdfan: --demo-missing takes cpu or gpu, not {other:?}"), true),
            },
            "--seconds" => args.seconds = iter.next().and_then(|s| s.parse().ok()),
            other => tell(
                &format!("mdfan: unknown argument {other:?} (use --demo, --demo-missing <cpu|gpu>, --seconds N)"),
                true,
            ),
        }
    }
    args
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--install-update") {
        let result = std::env::args().nth(2).ok_or_else(|| "Missing update version".to_owned())
            .and_then(|version| update::install_selected(&version));
        if let Err(error) = result {
            tell(&format!("Update stopped: {error}"), true);
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(CHECK_UPDATE_ARG) {
        std::process::exit(update::tray_check().into());
    }
    if std::env::args().nth(1).as_deref() == Some(pawnio::HELPER_ARG) {
        // The window that started this shows the result from the helper's record.
        if let Err(error) = pawnio::run_helper() {
            tell(&format!("PawnIO install stopped: {error}"), true);
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--relaunch-unelevated")) {
        // Setup, at the end of an update: the outcome goes to Setup's log and update-relaunch.txt.
        std::process::exit(relaunch::run());
    }
    let args = parse_args();
    // One window per kind: claim the mutex before anything else. When another window of this
    // kind is open already, wait briefly for its window to become available.
    let claim = match single::claim(if args.demo { DEMO_WINDOW_MUTEX } else { WINDOW_MUTEX }) {
        single::Claim::Other => return,
        single::Claim::Held(guard) => guard,
        single::Claim::Failed(error) => { tell(&error, true); std::process::exit(1); }
    };
    let board = if args.demo {
        BoardIdentity::from_strings(DEMO_BOARD.manufacturer, DEMO_BOARD.product)
    } else {
        BoardIdentity::read()
    };
    let (loaded, store) = if args.demo {
        (Loaded { bytes: None, config: Config::example(), name: Name::default(), error: None }, None)
    } else {
        let store = Configurations::for_user();
        (load(&board, &store), Some(store))
    };
    let config = loaded.config;
    let missing = args.missing.filter(|_| args.demo);

    let source: Box<dyn StatusSource> = if args.demo {
        match missing {
            Some(which) => Box::new(demo::DemoStatus::losing(config.clone(), Some(which), 6).with_history()),
            None => Box::new(demo::DemoStatus::new(config.clone()).with_history()),
        }
    } else {
        Box::new(ShmStatus::new(board))
    };
    let mut app = FanApp::new(config, false, loaded.error, source, args.seconds)
        .with_window_settings(window_settings::path(), args.demo)
        // A real window may start a stopped engine as it opens; the demo and a smoke run never do.
        .with_auto_start(!args.demo && args.seconds.is_none())
        .with_show_update(args.show_update);
    if let Some(store) = store {
        app = app.with_snapshot(store.ok(), loaded.name, loaded.bytes);
    }

    let title = if args.demo { format!("{WINDOW_TITLE} (demo)") } else { WINDOW_TITLE.to_string() };
    if let Err(e) = host::run(host_config(&title), app) {
        tell(&format!("mdfan: {e}"), true);
        std::process::exit(1);
    }
    drop(claim);
}
