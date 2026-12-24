//! The window checks releases and hands a verified installer to Windows for elevation.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::window_settings;
use fanctl_core::child_env;
use fanctl_core::control::UPDATE_NONE;
use mdshared_app::settings;
use mdshared_app::single_mutex::{self, Instance};
use mdshared_app::update::{self, Download, Platform, UpdateManifest, Version};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::OpenMutexW;
use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const REPO: &str = "https://github.com/Kaan88/mdfan";
const MANIFEST_URL: &str = "https://github.com/Kaan88/mdfan/releases/latest/download/mdfan-update.txt";
const MAX_SETUP_BYTES: u64 = 128 * 1024 * 1024;
const SETUP_MUTEX: &str = r"Global\mdfan-setup";
const SETUP_ARGS: &str = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE";
/// Written into the installation folder by the elevated waiter once Setup has exited.
pub const RESULT_FILE: &str = "update-result.txt";
/// Written into the installation folder by `mdfan.exe --relaunch-unelevated`, which Setup runs
/// at the end of an update: whether Explorer took the request to reopen the window. Its own
/// file, because the waiter of the version that started the update rewrites `RESULT_FILE`
/// after Setup has exited.
pub const RELAUNCH_FILE: &str = "update-relaunch.txt";
/// Setup's log of the last standalone update, in the installation folder: Setup logs into the
/// staging folder, which is removed after it, and copies the log here at exit (best effort).
pub const SETUP_LOG: &str = "update-setup.log";
/// How much of a result record is read: the records are a few short lines.
const MAX_RECORD_BYTES: u64 = 8 * 1024;
/// How much of a recorded reason the window shows.
const MAX_REASON_CHARS: usize = 300;
/// Where the updater asks Setup to log: inside the update's own new staging folder, so no other
/// program can hold the file open and make Setup stop because it cannot create its log.
const STAGED_SETUP_LOG: &str = "setup.log";

#[derive(Clone, Debug)]
pub struct Offer {
    pub version: Version,
    pub notes: Option<String>,
    setup: Download,
}

#[derive(Debug)]
pub enum Event {
    Checked(Result<Option<Offer>, String>),
    Installed(Result<single_mutex::Guard, String>),
    Managed,
}

pub fn managed_by_hub() -> bool {
    settings::data_dir("Hub").is_none_or(|dir| hub_manages(&dir))
}

fn hub_manages(hub_dir: &Path) -> bool {
    !matches!(fs::symlink_metadata(hub_dir.join("managed").join("mdfan")),
        Err(error) if error.kind() == io::ErrorKind::NotFound)
}

pub fn check() -> Event {
    if managed_by_hub() {
        return Event::Managed;
    }
    let result = mdshared_fetch::fetch_file(
        "mdfan",
        MANIFEST_URL,
        update::MAX_MANIFEST_BYTES,
        Duration::from_secs(15),
    )
    .map_err(|err| format!("Could not check for updates. {err}"))
    .and_then(|bytes| {
        let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|err| err.to_string())?;
        offer(&bytes, &current)
    });
    Event::Checked(result)
}

/// The daily check for the tray (`--check-update`), run by the engine with the user's rights.
/// The answer is the exit code. It shows nothing and never installs anything.
pub fn tray_check() -> u8 {
    let current = Version::parse(env!("CARGO_PKG_VERSION"));
    let (Some(path), Ok(current)) = (window_settings::path(), current) else { return UPDATE_NONE };
    if managed_by_hub() || elevated_work_running() {
        return UPDATE_NONE;
    }
    tray_answer(&path, mdshared_app::updater::unix_now(), &current, || match check() {
        Event::Checked(Ok(offer)) => Some(offer.map(|offer| offer.version.to_string())),
        _ => None,
    })
}

/// `look` goes online: `None` when that failed, else the newer version if there is one.
fn tray_answer(path: &Path, now: u64, current: &Version, look: impl FnOnce() -> Option<Option<String>>) -> u8 {
    if !window_settings::intact(path) {
        return UPDATE_NONE; // it may say no to checks, and must not be replaced from here
    }
    // Not under the preferences' lock: the window saves its settings through the same one.
    if window_settings::Preferences::load(path).tray_check_due(now)
        && let Some(found) = look()
        && window_settings::edit(path, |prefs| prefs.record_tray_check(now, found)).is_err()
    {
        return UPDATE_NONE;
    }
    window_settings::edit(path, |prefs| prefs.claim_update_notice(current)).unwrap_or(UPDATE_NONE)
}

fn offer(bytes: &[u8], current: &Version) -> Result<Option<Offer>, String> {
    let manifest = UpdateManifest::parse(bytes).map_err(|err| err.to_string())?;
    let Some(asset) = update::newer(current, &manifest, Platform::WindowsX64) else {
        return Ok(None);
    };
    let version = manifest.version;
    let filename = setup_filename(&version);
    let url = format!("{REPO}/releases/download/v{version}/{filename}");
    if asset.name != filename || asset.url != url {
        return Err("The release lists an unexpected setup file.".into());
    }
    let size = asset.size();
    let setup = Download::new(asset.url, asset.sha256).with_size(size);
    expected_size(&setup)?;
    Ok(Some(Offer {
        version,
        notes: manifest.notes,
        setup,
    }))
}

fn setup_filename(version: &Version) -> String {
    format!("mdfan-setup-{version}.exe")
}

fn expected_size(setup: &Download) -> Result<usize, String> {
    setup
        .size()
        .filter(|&size| (1..=MAX_SETUP_BYTES).contains(&size))
        .map(|size| size as usize)
        .ok_or_else(|| "The release lists an invalid setup file size.".into())
}

/// Windows PowerShell with an environment built from the system (`fanctl_core::child_env`), so
/// the elevated helper passes nothing from the user's environment to it.
fn powershell() -> Result<Command, String> {
    let mut cmd = child_env::powershell_command().map_err(|e| e.to_string())?;
    cmd.creation_flags(0x08000000).arg("-Command");
    Ok(cmd)
}

/// The waiter that starts the verified Setup and records its exit code. Setup inherits its
/// environment: the account's profile folders, where Setup and the engine write their logs, and
/// `TEMP` in the staging folder under the protected installation, where Setup unpacks itself.
fn waiter_command(setup: &Path, result: &Path, version: &str) -> Result<Command, String> {
    let staging = setup.parent().ok_or("Missing staging folder")?;
    let mut cmd = powershell()?;
    child_env::for_installer(&mut cmd, staging).map_err(|e| e.to_string())?;
    cmd.arg(include_str!("../../../installer/run-staged-update.ps1")).env("MDFAN_VERIFIED_SETUP", setup)
        .env("MDFAN_SETUP_ARGS", setup_args(staging)).env("MDFAN_UPDATE_RESULT", result).env("MDFAN_UPDATE_VERSION", version);
    Ok(cmd)
}

/// Setup's arguments: silent, as an update, logging to [`STAGED_SETUP_LOG`] in the staging
/// folder. Setup's DeinitializeSetup copies that log to [`SETUP_LOG`] in the installation folder
/// before it exits, and so before the waiter removes the staging folder.
fn setup_args(staging: &Path) -> String {
    format!("{SETUP_ARGS} /LOG=\"{}\"", staging.join(STAGED_SETUP_LOG).display())
}

fn protected_window_command() -> Result<Command, String> {
    let mut cmd = powershell()?;
    cmd.arg(concat!(
        include_str!("../../../installer/check-install-tree.ps1"),
        "\n[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\nGet-ProtectedEnginePath"
    ));
    Ok(cmd)
}

pub(crate) fn protected_window() -> Result<PathBuf, String> {
    let result = protected_window_command()?.output().map_err(|e| e.to_string())?;
    if !result.status.success() { return Err("Cannot verify the protected Program Files installation.".into()); }
    let path = PathBuf::from(std::str::from_utf8(&result.stdout).map_err(|e| e.to_string())?.trim())
        .with_file_name("mdfan.exe");
    if !path.is_absolute() || !path.is_file() { return Err("Installed update helper is unavailable.".into()); }
    Ok(path)
}

pub(crate) fn update_guard(name: &str) -> Result<single_mutex::Guard, String> {
    match single_mutex::acquire(name) {
        Instance::First(guard) if guard.held() => Ok(guard),
        _ => Err("Another update is active or the update lock is unavailable.".into()),
    }
}

pub fn install(offer: &Offer) -> Event {
    if managed_by_hub() { return Event::Managed; }
    Event::Installed((|| {
        let guard = update_guard("mdfan-update")?;
        ensure_setup_idle()?;
        launch_helper(&protected_window()?, &format!("--install-update {}", offer.version), false)?;
        Ok(guard)
    })())
}

/// Elevated entry point. Accept just the offered version, independently fetch release metadata,
/// then verify and launch from a unique directory under the protected installation.
pub fn install_selected(selected: &str) -> Result<(), String> {
    let _guard = update_guard("mdfan-stage-setup")?;
    let exe = protected_window()?;
    if std::env::current_exe().map_err(|e| e.to_string())? != exe {
        return Err("Run updates from the installed window.".into());
    }
    let offer = match check() {
        Event::Checked(Ok(Some(offer))) if offer.version.to_string() == selected => offer,
        Event::Checked(Err(error)) => return Err(error),
        _ => return Err("The selected release is no longer available for standalone update.".into()),
    };
    let bytes = mdshared_fetch::fetch_file("mdfan", &offer.setup.url, expected_size(&offer.setup)?, Duration::from_secs(180))
        .map_err(|e| e.to_string())?;
    let root = exe.parent().ok_or("Missing installation folder")?;
    let dir = tempfile::Builder::new().prefix("update-").tempdir_in(root).map_err(|e| e.to_string())?;
    let path = dir.path().join(setup_filename(&offer.version));
    fs::write(&path, bytes).map_err(|e| e.to_string())?;
    verify_setup(&path, &offer.setup)?;
    if managed_by_hub() { return Err("Updates are managed by Hub.".into()); }
    ensure_setup_idle()?;
    // A system process owns the wait so Setup can replace this helper. Only fixed program
    // text reaches the interpreter. The two paths are native data in the child's environment.
    let result = root.join(RESULT_FILE);
    let _ = fs::remove_file(&result);
    let mut waiter = waiter_command(&path, &result, &offer.version.to_string())?
        .stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::BufReader::new(waiter.stdout.take().unwrap()).read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim() != "started" {
        let _ = waiter.wait();
        return Err("Verified setup could not be started.".into());
    }
    let _ = dir.keep(); // The waiter's finally block removes this folder and what Setup left in it.
    Ok(())
}

/// The outcome of the last standalone update, recorded by the waiter after the window closed:
/// a fingerprint of the record and a message, when Setup failed and this window is still older
/// than the version it installed. The window shows each record once.
pub fn failed_update() -> Option<(String, String)> {
    let dir = std::env::current_exe().ok()?.parent()?.to_owned();
    let text = record_text(&read_record(&dir.join(RESULT_FILE)).ok()?);
    let message = failed_update_message(&text, &Version::parse(env!("CARGO_PKG_VERSION")).ok()?)?;
    Some((record_fingerprint(&text), message))
}

/// The message [`failed_update`] gives for `text`, without reading the installation folder.
#[cfg(test)]
pub fn failed_update_for_test(text: &str) -> Option<String> {
    failed_update_message(text, &Version::parse(env!("CARGO_PKG_VERSION")).ok()?)
}

/// FNV-1a of the record; the waiter writes a timestamp into it, so each attempt differs.
pub(crate) fn record_fingerprint(text: &str) -> String {
    let hash = text.trim().bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

/// The value of `name=` in a record of `name=value` lines.
fn record_field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines().find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('=')).map(str::trim)
}

/// The reopen record `--relaunch-unelevated` writes: the version that tried, `relaunch=ok` or
/// `relaunch=failed` with the error on one line, and when.
pub fn relaunch_record(version: &str, outcome: &Result<(), String>, at_ms: u64) -> String {
    match outcome {
        Ok(()) => format!("version={version}\r\nrelaunch=ok\r\nat={at_ms}\r\n"),
        Err(error) => {
            let error = error.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("version={version}\r\nrelaunch=failed\r\nerror={error}\r\nat={at_ms}\r\n")
        }
    }
}

/// A failed reopen after the last update, when this window is the version Setup installed: a
/// fingerprint of the record and the message to show once. `None` for a reopen that worked and
/// for a record without the field.
pub fn failed_relaunch() -> Option<(String, String)> {
    let dir = std::env::current_exe().ok()?.parent()?.to_owned();
    let bytes = read_record(&dir.join(RELAUNCH_FILE)).ok()?;
    relaunch_failure(&bytes, &Version::parse(env!("CARGO_PKG_VERSION")).ok()?)
}

/// The first [`MAX_RECORD_BYTES`] of a result record.
fn read_record(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(MAX_RECORD_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A record as text: UTF-8, with anything else (Setup's ANSI text from an older build, a cut
/// character at the cap) replaced rather than refused, and without a byte-order mark.
fn record_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

fn relaunch_failure(bytes: &[u8], current: &Version) -> Option<(String, String)> {
    let text = record_text(bytes);
    let message = failed_relaunch_message(&text, current)?;
    Some((record_fingerprint(&text), message))
}

/// A recorded reason as one line of plain text: control characters become spaces, runs of
/// spaces one, and at most [`MAX_REASON_CHARS`] characters are kept.
fn plain_reason(text: &str) -> String {
    let text = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX_REASON_CHARS) {
        Some((end, _)) => format!("{}\u{2026}", text[..end].trim_end()),
        None => text,
    }
}

fn failed_relaunch_message(text: &str, current: &Version) -> Option<String> {
    let version = Version::parse(record_field(text, "version")?).ok()?;
    if version != *current || record_field(text, "relaunch")? != "failed" {
        return None;
    }
    let why = record_field(text, "error").map(plain_reason).filter(|error| !error.is_empty())
        .map_or_else(String::new, |error| format!(" ({})", error.trim_end_matches('.')));
    Some(format!(
        "mdfan {version} was installed, but the window could not be reopened after the update{why}. Setup's log is {SETUP_LOG} in the installation folder."
    ))
}

fn failed_update_message(text: &str, current: &Version) -> Option<String> {
    let field = |name: &str| record_field(text, name);
    let version = Version::parse(field("version")?).ok()?;
    if version <= *current {
        return None; // Installed after all, or an older record.
    }
    match field("exit") {
        Some("0") => None,
        Some("") | None => Some(format!("The update to mdfan {version} did not finish: Setup could not be started or waited for. mdfan {current} is still installed.")),
        Some(code) => Some(format!("The update to mdfan {version} failed: Setup exited with code {code}. mdfan {current} is still installed; see the engine log or run the installer again.")),
    }
}

fn verify_setup(path: &Path, setup: &Download) -> Result<(), String> {
    let read_error = |err| format!("Could not read the downloaded setup. {err}");
    if path.metadata().map_err(read_error)?.len() != expected_size(setup)? as u64 {
        return Err("The downloaded setup does not match the release size.".into());
    }
    if !update::verify_sha256_file(path, &setup.sha256).map_err(read_error)? {
        return Err("The downloaded setup failed SHA-256 verification.".into());
    }
    Ok(())
}

/// Whether a mutex named `name` exists: `Some(true)` when it opens or exists but refuses this
/// process, `Some(false)` when there is none, `None` when that cannot be told (for example the
/// name belongs to another kind of object).
pub(crate) fn mutex_exists(name: &str) -> Option<bool> {
    let name = wide(name);
    // SAFETY: a NUL-terminated name; a non-null result is a handle closed right here.
    let mutex = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
    if !mutex.is_null() {
        unsafe { CloseHandle(mutex) };
        return Some(true);
    }
    match io::Error::last_os_error().raw_os_error().map(|code| code as u32) {
        Some(ERROR_FILE_NOT_FOUND) => Some(false),
        Some(ERROR_ACCESS_DENIED) => Some(true),
        _ => None,
    }
}

pub(crate) fn ensure_setup_idle() -> Result<(), String> {
    setup_idle(SETUP_MUTEX)
}

/// Inno Setup holds its mutex while installing, including after the updating window exits.
/// Idle only when the name is known to be absent.
fn setup_idle(name: &str) -> Result<(), String> {
    match mutex_exists(name) {
        Some(false) => Ok(()),
        _ => Err("mdfan Setup is already running, or its lock is unavailable.".into()),
    }
}

/// Whether elevated update work is running now, as an unelevated window can tell: Setup (its
/// mutex), or the maintenance barrier Setup and the PawnIO helper hold while they replace the
/// programs or the driver. A name that exists but cannot be inspected counts as running.
pub fn elevated_work_running() -> bool {
    elevated_work_running_for(SETUP_MUTEX, fanctl_core::ownership::MAINTENANCE_BARRIER)
}

/// [`elevated_work_running`] for the given mutex names. Anything but a barrier known to be
/// absent counts as busy, a squatted one included: the real barrier is admin-only, so this
/// unelevated window cannot open it to tell it from one another program made first. Waiting
/// for a squatter only costs the automatic start, which the person can still do by hand.
fn elevated_work_running_for(setup: &str, barrier: &str) -> bool {
    use fanctl_core::object_security::{Found, find_mutex};
    setup_idle(setup).is_err() || !matches!(find_mutex(barrier), Ok(Found::Absent))
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn setup_command(path: &Path, parameters: &str) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    (wide(path), wide("runas"), wide(parameters))
}

/// Asks Windows to start the installed helper elevated with `parameters`. With `keep_process`
/// the helper's process handle is returned (when Windows gives one) so the caller can wait.
pub(crate) fn launch_helper(path: &Path, parameters: &str, keep_process: bool) -> Result<Option<OwnedHandle>, String> {
    let (file, verb, parameters) = setup_command(path, parameters);
    let directory = wide(path.parent().ok_or("Could not locate the protected mdfan installation.")?);
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | if keep_process { SEE_MASK_NOCLOSEPROCESS } else { 0 },
        lpFile: file.as_ptr(),
        lpVerb: verb.as_ptr(),
        lpParameters: parameters.as_ptr(),
        lpDirectory: directory.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|err| format!("Could not initialize the Windows shell. {err}"))?;
        let error = (ShellExecuteExW(&mut launch) == 0).then(io::Error::last_os_error);
        CoUninitialize();
        if let Some(error) = error {
            return Err(format!("Could not start the mdfan update helper. {error}"));
        }
    }
    // SAFETY: with SEE_MASK_NOCLOSEPROCESS a non-null hProcess is a handle the caller owns.
    Ok((keep_process && !launch.hProcess.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(launch.hProcess) }))
}

pub fn open_folder(path: Option<PathBuf>) -> Result<(), String> {
    let path = path.ok_or("The folder path is unavailable.")?;
    if !path.is_dir() {
        return Err(format!("The folder does not exist yet. {}", path.display()));
    }
    let folder = wide(&path);
    let verb = wide("open");
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpFile: folder.as_ptr(),
        lpVerb: verb.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut launch) } == 0 {
        return Err(format!("Could not open the folder. {}", io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &[u8] = b"manifest: 1\n\
version: 1.2.3\n\
notes: mdfan 1.2.3 for Windows.\n\
windows-x86_64.asset: mdfan-setup-1.2.3.exe\n\
windows-x86_64.url: https://github.com/Kaan88/mdfan/releases/download/v1.2.3/mdfan-setup-1.2.3.exe\n\
windows-x86_64.sha256: ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n\
windows-x86_64.size: 3\n";

    #[test]
    fn release_manifest_parses_and_only_newer_versions_are_offered() {
        let manifest = UpdateManifest::parse(MANIFEST).unwrap();
        assert_eq!(manifest.asset(Platform::WindowsX64).unwrap().size(), Some(3));
        for (current, offered) in [
            ("1.2.2", true),
            ("1.2.3-rc.1", true),
            ("1.2.3", false),
            ("1.10.0", false),
        ] {
            assert_eq!(
                offer(MANIFEST, &Version::parse(current).unwrap()).unwrap().is_some(),
                offered
            );
        }
    }

    #[test]
    fn the_tray_goes_online_once_a_day_and_announces_each_version_once() {
        use fanctl_core::control::{UPDATE_KNOWN, UPDATE_NEW};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.toml");
        let current = Version::parse("1.2.2").unwrap();
        let hour = 3600;
        let start = 1000 * 24 * hour;
        let offline = || -> Option<Option<String>> { panic!("this poll must not go online") };
        let found = |version: &str| { let version = version.to_owned(); move || Some(Some(version)) };
        // A failed check is tried again at the next poll, not a day later.
        assert_eq!(tray_answer(&path, start, &current, || None), UPDATE_NONE);
        assert_eq!(tray_answer(&path, start + hour, &current, found("1.2.3")), UPDATE_NEW);
        assert_eq!(tray_answer(&path, start + 2 * hour, &current, offline), UPDATE_KNOWN);
        assert_eq!(tray_answer(&path, start + 25 * hour, &current, found("1.2.3")), UPDATE_KNOWN);
        assert_eq!(tray_answer(&path, start + 49 * hour, &current, found("1.10.0")), UPDATE_NEW);
        // The window's own daily check, which also covers PawnIO, is not used up.
        assert!(window_settings::edit(&path, |prefs| prefs.claim_automatic_check(start + 49 * hour)).unwrap());
        // Installed since: nothing to offer, without going online.
        let newer = Version::parse("1.10.0").unwrap();
        assert_eq!(tray_answer(&path, start + 50 * hour, &newer, offline), UPDATE_NONE);
        // Turned off: no check and no notice.
        window_settings::edit(&path, |prefs| prefs.automatic_updates = false).unwrap();
        assert_eq!(tray_answer(&path, start + 500 * hour, &current, offline), UPDATE_NONE);
        // A file that cannot be read may say so too, and is left alone.
        let kept = fs::read(&path).unwrap();
        fs::write(&path, "automatic_updates = false\nbackdrop = [").unwrap();
        assert_eq!(tray_answer(&path, start + 500 * hour, &current, offline), UPDATE_NONE);
        assert_eq!(fs::read(&path).unwrap(), b"automatic_updates = false\nbackdrop = [");
        fs::write(&path, kept).unwrap();
        // A withdrawn release is forgotten.
        window_settings::edit(&path, |prefs| prefs.automatic_updates = true).unwrap();
        assert_eq!(tray_answer(&path, start + 500 * hour, &current, || Some(None)), UPDATE_NONE);
    }

    #[test]
    fn empty_setup_assets_are_refused() {
        let text = std::str::from_utf8(MANIFEST).unwrap().replace("size: 3", "size: 0");
        assert!(offer(text.as_bytes(), &Version::parse("1.2.2").unwrap()).is_err());
    }

    #[test]
    fn setup_must_match_both_size_and_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.exe");
        let setup = offer(MANIFEST, &Version::parse("1.2.2").unwrap())
            .unwrap()
            .unwrap()
            .setup;
        fs::write(&path, b"abc").unwrap();
        assert!(verify_setup(&path, &setup).is_ok());
        fs::write(&path, b"abd").unwrap();
        assert!(verify_setup(&path, &setup).unwrap_err().contains("SHA-256"));
        fs::write(&path, b"ab").unwrap();
        assert!(verify_setup(&path, &setup).unwrap_err().contains("size"));
    }

    #[test]
    fn setup_command_keeps_the_executable_separate_from_parameters() {
        let path = Path::new(r"C:\Program Files\mdfan\mdfan.exe");
        let (file, verb, args) = setup_command(path, "--install-update 1.2.3");
        assert_eq!(file, wide(path));
        assert_eq!(verb, wide("runas"));
        assert_eq!(args, wide("--install-update 1.2.3"));
        assert_eq!(setup_command(path, crate::pawnio::HELPER_ARG).2, wide("--install-pawnio"));
        assert_eq!(SETUP_ARGS, "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE");
        // Setup logs inside its own new staging folder, which nothing else can hold open.
        assert_eq!(
            setup_args(Path::new(r"C:\Program Files\mdfan\update-x")),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE /LOG="C:\Program Files\mdfan\update-x\setup.log""#
        );
    }

    #[test]
    fn a_failed_reopen_is_reported_by_the_version_that_tried() {
        let current = Version::parse("1.2.3").unwrap();
        let failed = relaunch_record("1.2.3", &Err("the desktop window: Explorer returned nothing\r\n(tried 5 times)".into()), 7);
        assert_eq!(
            failed,
            "version=1.2.3\r\nrelaunch=failed\r\nerror=the desktop window: Explorer returned nothing (tried 5 times)\r\nat=7\r\n"
        );
        assert_eq!(
            failed_relaunch_message(&failed, &current).unwrap(),
            "mdfan 1.2.3 was installed, but the window could not be reopened after the update (the desktop window: \
             Explorer returned nothing (tried 5 times)). Setup's log is update-setup.log in the installation folder."
        );
        // Setup's own line when the helper could not run, without an error field.
        assert!(failed_relaunch_message("version=1.2.3\r\nrelaunch=failed\r\n", &current).unwrap()
            .ends_with("after the update. Setup's log is update-setup.log in the installation folder."));
        let ok = relaunch_record("1.2.3", &Ok(()), 8);
        assert_eq!(ok, "version=1.2.3\r\nrelaunch=ok\r\nat=8\r\n");
        assert_eq!(failed_relaunch_message(&ok, &current), None);
        // Another version's record, and records without the field (the waiter's), say nothing.
        assert_eq!(failed_relaunch_message(&failed, &Version::parse("1.2.4").unwrap()), None);
        assert_eq!(failed_relaunch_message("version=1.2.3\r\nexit=0\r\nat=5\r\n", &current), None);
        assert_eq!(failed_relaunch_message("garbage", &current), None);
        assert_ne!(record_fingerprint(&failed), record_fingerprint(&relaunch_record("1.2.3", &Err("x".into()), 9)));
    }

    #[test]
    fn a_reopen_record_is_read_capped_and_lossily() {
        let current = Version::parse("1.2.3").unwrap();
        // Setup's ANSI text from an older build, or any stray byte, still reads.
        let bytes = b"version=1.2.3\r\nrelaunch=failed\r\nerror=Zugriff verweigert \xfc\r\nat=1\r\n";
        let (_, message) = relaunch_failure(bytes, &current).expect("invalid UTF-8 is read lossily");
        assert!(message.contains("(Zugriff verweigert \u{fffd})"), "{message}");
        // A byte-order mark does not hide the first field.
        assert!(relaunch_failure(b"\xef\xbb\xbfversion=1.2.3\r\nrelaunch=failed\r\n", &current).is_some());
        // Control characters do not reach the window, and the reason is bounded.
        let noisy = b"version=1.2.3\r\nrelaunch=failed\r\nerror=a\x07b\x1b[31mc\rd\te\r\n";
        let (_, message) = relaunch_failure(noisy, &current).unwrap();
        assert!(message.contains("(a b [31mc d e)"), "{message}");
        let long = format!("version=1.2.3\r\nrelaunch=failed\r\nerror={}\r\n", "x".repeat(5000));
        let (_, message) = relaunch_failure(long.as_bytes(), &current).unwrap();
        assert!(message.chars().count() < MAX_REASON_CHARS + 200, "{}", message.len());
        assert!(message.contains("x\u{2026})"), "{message}");
        // Setup's own records differ by their `at`, so a repeated failure is shown again.
        let setup = |at: &str| format!("version=1.2.3\r\nrelaunch=failed\r\nerror=same\r\nat={at}\r\n");
        let first = relaunch_failure(setup("20261213120000").as_bytes(), &current).unwrap();
        let second = relaunch_failure(setup("20261213120001").as_bytes(), &current).unwrap();
        assert_eq!(first.1, second.1);
        assert_ne!(first.0, second.0);
    }

    #[test]
    fn an_oversized_record_is_read_only_up_to_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(RELAUNCH_FILE);
        let mut text = b"version=1.2.3\r\nrelaunch=failed\r\nerror=".to_vec();
        text.resize(1024 * 1024, b'y');
        fs::write(&path, &text).unwrap();
        let bytes = read_record(&path).unwrap();
        assert_eq!(bytes.len() as u64, MAX_RECORD_BYTES);
        let (_, message) = relaunch_failure(&bytes, &Version::parse("1.2.3").unwrap()).unwrap();
        assert!(message.chars().count() < MAX_REASON_CHARS + 200);
        assert!(read_record(&dir.path().join("missing.txt")).is_err());
    }

    #[test]
    fn the_waiters_record_reads_the_same_with_or_without_a_relaunch_field() {
        let current = Version::parse("1.2.2").unwrap();
        let plain = "version=1.2.3\r\nexit=1\r\nat=5\r\n";
        let with = "version=1.2.3\r\nexit=1\r\nrelaunch=failed\r\nerror=x\r\nat=5\r\n";
        assert_eq!(failed_update_message(plain, &current), failed_update_message(with, &current));
        assert!(failed_update_message(plain, &current).is_some());
        assert_eq!(record_field(with, "relaunch"), Some("failed"));
        assert_eq!(record_field(plain, "relaunch"), None);
    }

    #[test]
    fn staged_update_cleanup_waits_and_removes_only_its_own_directory() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let sibling = root.path().join("keep");
        fs::write(&sibling, "keep").unwrap();
        let system = powershell().unwrap().get_current_dir().unwrap().to_owned();
        for valid in [true, false] {
            let dir = root.path().join("stage");
            fs::create_dir(&dir).unwrap();
            let path = dir.join("fixture.exe");
            if valid {
                // A harmless zero-exit child exercises the wait and cleanup without running setup.
                fs::copy(system.join("cmd.exe"), &path).unwrap();
            } else {
                fs::write(&path, b"invalid executable").unwrap();
            }
            let record = root.path().join(RESULT_FILE);
            // Setup leaves files in its TEMP, the staging folder: they go with it.
            fs::write(dir.join("left-by-setup.tmp"), b"").unwrap();
            let result = waiter_command(&path, &record, "9.9.9").unwrap()
                .env("MDFAN_SETUP_ARGS", "/d /c exit 3").output().unwrap();
            assert_eq!(result.status.success(), valid);
            assert!(!dir.exists());
            assert!(sibling.exists());
            // Setup's own exit code reaches the durable record, written after cleanup.
            let text = fs::read_to_string(&record).unwrap();
            let expected = if valid { "exit=3" } else { "exit=\r\n" };
            assert!(text.contains("version=9.9.9") && text.contains(expected), "{text:?}");
            let current = Version::parse("1.0.0").unwrap();
            assert!(failed_update_message(&text, &current).unwrap().contains("9.9.9"));
            assert!(text.contains("at="), "each attempt is distinguishable: {text:?}");
        }
    }

    #[test]
    fn the_helpers_programs_get_only_the_system_environment() {
        use fanctl_core::child_env::{assert_clean, envs_of};
        let command = protected_window_command().unwrap();
        assert_clean(&command, &["PSModulePath"]);
        let args: Vec<_> = command.get_args().take(3).collect();
        assert_eq!(args, ["-NoProfile", "-NonInteractive", "-Command"]);
        let stage = Path::new(r"C:\Program Files\mdfan\update-x");
        let waiter = waiter_command(&stage.join("mdfan-setup-1.2.3.exe"), Path::new(r"C:\Program Files\mdfan\r.txt"), "1.2.3").unwrap();
        let profile = ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "PSModulePath"];
        let ours = ["MDFAN_VERIFIED_SETUP", "MDFAN_SETUP_ARGS", "MDFAN_UPDATE_RESULT", "MDFAN_UPDATE_VERSION"];
        assert_clean(&waiter, &[&profile[..], &ours[..]].concat());
        let envs = envs_of(&waiter);
        let get = |name: &str| envs.iter().find(|(k, _)| k == name).and_then(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("TEMP"), stage.as_os_str());
        assert!(get("MDFAN_SETUP_ARGS").to_string_lossy().ends_with(r#" /UPDATE /LOG="C:\Program Files\mdfan\update-x\setup.log""#));
        assert_eq!(get("TMP"), stage.as_os_str());
    }

    #[test]
    fn a_failed_update_is_reported_until_the_newer_version_runs() {
        let current = Version::parse("1.2.2").unwrap();
        let failed = failed_update_message("version=1.2.3\r\nexit=1\r\n", &current).unwrap();
        assert!(failed.contains("1.2.3") && failed.contains("code 1") && failed.contains("1.2.2"));
        assert!(failed_update_message("version=1.2.3\r\nexit=\r\n", &current).unwrap().contains("did not finish"));
        assert!(failed_update_message("version=1.2.3\r\nexit=0\r\n", &current).is_none());
        assert!(failed_update_message("version=1.2.3\r\nexit=1\r\n", &Version::parse("1.2.3").unwrap()).is_none());
        assert!(failed_update_message("garbage", &current).is_none());
        assert_eq!(record_fingerprint("version=1.2.3\r\nexit=1\r\nat=5\r\n"), record_fingerprint("version=1.2.3\r\nexit=1\r\nat=5"));
        assert_ne!(record_fingerprint("version=1.2.3\r\nexit=1\r\nat=5"), record_fingerprint("version=1.2.3\r\nexit=1\r\nat=6"));
    }

    /// A mutex named `name`, created by this test and closed when dropped.
    fn test_mutex(name: &str) -> OwnedHandle {
        let text = wide(name);
        let handle = unsafe { windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, text.as_ptr()) };
        assert!(!handle.is_null(), "{}", io::Error::last_os_error());
        unsafe { OwnedHandle::from_raw_handle(handle) }
    }

    #[test]
    fn setup_or_the_barrier_counts_as_elevated_work() {
        let unique = format!("{}-{:?}", std::process::id(), std::time::SystemTime::now());
        let setup = format!(r"Local\mdfan-test-setup-{unique}");
        let barrier = format!(r"Local\mdfan-test-barrier-{unique}");
        assert_eq!(mutex_exists(&setup), Some(false));
        assert!(!elevated_work_running_for(&setup, &barrier), "neither exists");
        let held = test_mutex(&setup);
        assert_eq!(mutex_exists(&setup), Some(true));
        assert!(setup_idle(&setup).is_err());
        assert!(elevated_work_running_for(&setup, &barrier), "Setup runs");
        drop(held);
        assert!(setup_idle(&setup).is_ok());
        let held = test_mutex(&barrier);
        assert!(elevated_work_running_for(&setup, &barrier), "the barrier exists");
        drop(held);
        assert!(!elevated_work_running_for(&setup, &barrier), "both gone again");
    }

    #[test]
    fn only_mdfans_hub_marker_stands_down_its_updater() {
        let local = tempfile::tempdir().unwrap();
        let hub = local.path().join("Hub");
        let managed = hub.join("managed");
        fs::create_dir_all(&managed).unwrap();
        fs::write(managed.join("mdcap"), "hub").unwrap();
        fs::write(local.path().join("mdfan"), "hub").unwrap();
        assert!(!hub_manages(&hub));
        fs::write(managed.join("mdfan"), "hub").unwrap();
        assert!(hub_manages(&hub));
    }
}
