//! PawnIO driver updates. The window compares the installed PawnIO with the latest release of
//! the official installer (github.com/namazso/PawnIO.Setup). Installing runs in the elevated
//! helper (`mdfan.exe --install-pawnio`): it fetches the release again, checks the download's
//! Authenticode signer and version, stops the engine so the BIOS has the fans, runs PawnIO's own
//! installer and starts the engine again. The engine itself never goes online.

use std::fmt;
use std::fs;
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_64KEY, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW,
    RegOpenKeyExW,
};

use fanctl_core::child_env;

use crate::update;

/// GitHub's latest-release record: `fetch_file` follows redirects but does not say where they
/// led, so the `latest/download` redirect cannot name the version; this JSON does.
const RELEASE_API: &str = "https://api.github.com/repos/namazso/PawnIO.Setup/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/namazso/PawnIO.Setup/releases/download/";
const ASSET: &str = "PawnIO_setup.exe";
const MAX_RELEASE_BYTES: usize = 256 * 1024;
const MAX_SETUP_BYTES: u64 = 32 * 1024 * 1024;
const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO";
/// The leaf certificate that signs the official installer.
const SIGNER_CN: &str = "namazso.eu";
const SIGNER_O: &str = "namazso";
/// Switches from the installer's usage text: `[-install] [-uninstall] [-unrestricted] [-debuginfo] [-silent]`.
const INSTALL_ARGS: &str = "-install -silent";
/// The installer's Windows error code for success with a restart needed.
const RESTART_REQUIRED: u32 = 3010;
/// Written into the installation folder by the helper; the next window start shows a failure
/// or a needed restart once.
pub const RESULT_FILE: &str = "pawnio-result.txt";
pub const HELPER_ARG: &str = "--install-pawnio";

/// A PawnIO version: one to four dot-separated decimal parts of 0..=65535, missing parts 0,
/// read the same way as Setup's `ParseVersion` (DisplayVersion is "2.2.0.0", tags are "2.2.0").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u16; 4]);

impl Version {
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = [0u16; 4];
        for (index, part) in text.trim().split('.').enumerate() {
            if index == 4 || part.is_empty() || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            parts[index] = part.parse().ok()?;
        }
        Some(Version(parts))
    }
}

impl fmt::Display for Version {
    /// At least three parts; a fourth only when it is not zero ("2.2.0.0" shows as 2.2.0).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}")?;
        if d != 0 { write!(f, ".{d}")?; }
        Ok(())
    }
}

/// The oldest PawnIO the official installer upgrades in place, from `installer/pawnio.ini`.
fn upgrade_floor() -> Version {
    let ini = include_str!("../../../installer/pawnio.ini");
    ini.lines().find_map(|line| Version::parse(line.trim().strip_prefix("UpgradesFrom=")?))
        .expect("installer/pawnio.ini names UpgradesFrom")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installed {
    Missing,
    /// Installed, but its DisplayVersion is absent or not a version: never treated as old.
    Unreadable,
    Version(Version),
}

/// What the latest release offers: the version from its tag and the one asset's size and
/// GitHub-computed SHA-256, when GitHub lists one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The tag as GitHub spells it, for the download URL; it parsed as `version`.
    tag: String,
    size: u64,
    sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Install this release; `missing` when PawnIO is not installed at all.
    Offer { missing: bool },
    Current,
    /// Older than the installer can upgrade in place; Setup leaves such installs alone too.
    TooOld,
    Unreadable,
}

#[cfg(test)]
impl Release {
    pub fn for_test(version: &str) -> Release {
        Release { version: Version::parse(version).unwrap(), tag: version.into(), size: 1, sha256: None }
    }
}

pub fn decide(installed: &Installed, release: Version) -> Decision {
    match installed {
        Installed::Missing => Decision::Offer { missing: true },
        Installed::Unreadable => Decision::Unreadable,
        Installed::Version(have) if *have >= release => Decision::Current,
        Installed::Version(have) if *have < upgrade_floor() => Decision::TooOld,
        Installed::Version(_) => Decision::Offer { missing: false },
    }
}

/// The window's check: the installed driver (local) and the latest release (online).
#[derive(Clone, Debug)]
pub struct Check {
    pub installed: Installed,
    pub release: Result<Release, String>,
}

impl Check {
    pub fn decision(&self) -> Option<Decision> {
        self.release.as_ref().ok().map(|release| decide(&self.installed, release.version))
    }

    /// The release to install, when one is offered.
    pub fn offer(&self) -> Option<Version> {
        match (self.decision(), &self.release) {
            (Some(Decision::Offer { .. }), Ok(release)) => Some(release.version),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum Event {
    Checked(Check),
    /// The helper exited: what its record says, or why there is no record.
    Installed(Result<Report, String>),
}

pub fn check() -> Event {
    Event::Checked(Check { installed: installed(), release: fetch_release() })
}

#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn fetch_release() -> Result<Release, String> {
    let bytes = mdshared_fetch::fetch_file("mdfan", RELEASE_API, MAX_RELEASE_BYTES, Duration::from_secs(15))
        .map_err(|err| format!("Could not check for PawnIO updates. {err}"))?;
    parse_release(&bytes)
}

/// Reads GitHub's release JSON. Only a published numeric tag with exactly one `PawnIO_setup.exe`
/// at the expected URL and of a plausible size is accepted.
fn parse_release(bytes: &[u8]) -> Result<Release, String> {
    let unreadable = "Could not read the latest PawnIO release.";
    let json: ReleaseJson = serde_json::from_slice(bytes).map_err(|_| unreadable.to_owned())?;
    let version = Version::parse(&json.tag_name).filter(|_| !json.draft && !json.prerelease)
        .ok_or_else(|| format!("The latest PawnIO release has an unexpected tag {:?}.", json.tag_name.chars().take(40).collect::<String>()))?;
    let mut assets = json.assets.iter().filter(|asset| asset.name == ASSET);
    let (Some(asset), None) = (assets.next(), assets.next()) else {
        return Err("The latest PawnIO release has no single PawnIO_setup.exe.".into());
    };
    if asset.browser_download_url != download_url(&json.tag_name) || !(1..=MAX_SETUP_BYTES).contains(&asset.size) {
        return Err("The latest PawnIO release lists an unexpected installer.".into());
    }
    let sha256 = match asset.digest.as_deref() {
        None => None,
        Some(digest) => Some(digest.strip_prefix("sha256:")
            .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase)
            .ok_or("The latest PawnIO release lists an unexpected checksum.")?),
    };
    Ok(Release { version, tag: json.tag_name.clone(), size: asset.size, sha256 })
}

/// Only reached with a tag that parsed as a version, so it holds digits and dots only.
fn download_url(tag: &str) -> String {
    format!("{DOWNLOAD_PREFIX}{tag}/{ASSET}")
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// PawnIO's DisplayVersion in the 64-bit registry view, where its installer records itself.
pub fn installed() -> Installed {
    let key_name = wide(UNINSTALL_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the name is NUL-terminated and `key` receives a handle closed below.
    let opened = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, key_name.as_ptr(), 0, KEY_QUERY_VALUE | KEY_WOW64_64KEY, &mut key) };
    if opened == ERROR_FILE_NOT_FOUND {
        return Installed::Missing;
    }
    if opened != 0 {
        return Installed::Unreadable;
    }
    let value = wide("DisplayVersion");
    let mut buffer = [0u16; 64];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: `key` is open, the buffer and its byte size match, and RRF_RT_REG_SZ terminates it.
    let read = unsafe {
        RegGetValueW(key, std::ptr::null(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.as_mut_ptr().cast(), &mut size)
    };
    unsafe { RegCloseKey(key) };
    if read != 0 {
        return Installed::Unreadable;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16(&buffer[..len]).ok().and_then(|text| Version::parse(&text))
        .map_or(Installed::Unreadable, Installed::Version)
}

// ---- the window's side of an install --------------------------------------------------------

/// A started helper: its process, when Windows gave one, where it writes its record, and when
/// it was started, so an older record is not taken for its result.
pub struct Launched {
    process: Option<OwnedHandle>,
    record: std::path::PathBuf,
    since: u64,
}

fn now_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// Asks Windows to elevate the installed helper. The helper is told only "install PawnIO": it
/// decides the release and does every check itself.
pub fn launch() -> Result<Launched, String> {
    let _guard = update::update_guard("mdfan-update")?;
    update::ensure_setup_idle()?;
    let helper = update::protected_window()?;
    let record = helper.with_file_name(RESULT_FILE);
    let since = now_ns();
    let process = update::launch_helper(&helper, HELPER_ARG, true)?;
    Ok(Launched { process, record, since })
}

/// Waits for the helper, then reads the record it wrote. Runs on a thread of its own.
pub fn wait(launched: Launched) -> Event {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    let Some(process) = launched.process else {
        return Event::Installed(Err("The PawnIO install started. Its result shows here the next time mdfan starts.".into()));
    };
    // SAFETY: the handle is the helper's process handle, open until `process` drops.
    unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
    let text = fs::read_to_string(&launched.record).unwrap_or_default();
    Event::Installed(Report::parse_since(&text, launched.since)
        .ok_or_else(|| "The PawnIO install stopped before it began.".to_owned()))
}

/// The helper's record of one attempt, as `key=value` lines. `at` makes each attempt unique.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub ok: bool,
    /// The installer's exit code, when it ran.
    pub exit: Option<u32>,
    pub message: String,
}

impl Report {
    fn failed(message: impl Into<String>) -> Report {
        Report { ok: false, exit: None, message: message.into() }
    }

    pub fn restart(&self) -> bool {
        self.exit == Some(RESTART_REQUIRED)
    }

    fn to_text(&self, at: u64) -> String {
        let exit = self.exit.map(|code| code.to_string()).unwrap_or_default();
        let message: String = self.message.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        format!("ok={}\r\nexit={exit}\r\nmessage={message}\r\nat={at}\r\n", u8::from(self.ok))
    }

    pub fn parse(text: &str) -> Option<Report> {
        let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(str::trim);
        let ok = match field("ok")? { "1" => true, "0" => false, _ => return None };
        let exit = match field("exit")? { "" => None, code => Some(code.parse().ok()?) };
        let message = field("message").filter(|m| !m.is_empty())?.to_owned();
        Some(Report { ok, exit, message })
    }

    /// The record, when it was written at or after `since` (nanoseconds since 1970).
    fn parse_since(text: &str, since: u64) -> Option<Report> {
        let at: u64 = text.lines().find_map(|line| line.strip_prefix("at="))?.trim().parse().ok()?;
        (at >= since).then(|| Report::parse(text)).flatten()
    }

    /// What a window start shows once: failures and a needed restart, not a plain success.
    pub fn worth_showing_at_start(&self) -> bool {
        !self.ok || self.restart()
    }
}

/// The last helper record, with a fingerprint so each one is shown once.
pub fn last_report() -> Option<(String, Report)> {
    let text = fs::read_to_string(std::env::current_exe().ok()?.with_file_name(RESULT_FILE)).ok()?;
    Some((update::record_fingerprint(&text), Report::parse(&text)?))
}

// ---- the elevated helper ---------------------------------------------------------------------

/// Elevated entry point. Returns an error only when no record could be written.
pub fn run_helper() -> Result<(), String> {
    let _guard = update::update_guard("mdfan-stage-setup")?;
    let exe = update::protected_window()?;
    if std::env::current_exe().map_err(|e| e.to_string())? != exe {
        return Err("Run the PawnIO install from the installed window.".into());
    }
    let root = exe.parent().ok_or("Missing installation folder")?;
    let record = root.join(RESULT_FILE);
    let _ = fs::remove_file(&record);
    let report = install_in(root);
    fs::write(&record, report.to_text(now_ns())).map_err(|e| format!("{} (the result could not be recorded: {e})", report.message))
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A program the helper starts: the environment comes from the system (`fanctl_core::child_env`),
/// with the account's profile folders, where the engine writes its log, and `TEMP` in `temp`,
/// the staging folder under the protected installation. Nothing comes from the user's environment.
fn helper_command(program: &Path, args: &str, dir: &Path, temp: &Path) -> Result<Command, String> {
    let mut command = child_env::system_command(program).map_err(|e| e.to_string())?;
    child_env::for_installer(&mut command, temp).map_err(|e| e.to_string())?;
    command.raw_arg(args).current_dir(dir).creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

fn run(program: &Path, args: &str, dir: &Path, temp: &Path) -> Result<u32, String> {
    let status = helper_command(program, args, dir, temp)?.status().map_err(|e| e.to_string())?;
    // A Windows exit code is 32 bits; Rust reports it as i32.
    status.code().map(|code| code as u32).ok_or_else(|| "no exit code".to_owned())
}

/// The machine-wide maintenance barrier Setup holds: while it exists no engine or recovery tool
/// takes the fans, so nothing reaches PawnIO while its installer replaces it.
struct Maintenance {
    _mutex: OwnedHandle,
}

impl Maintenance {
    fn begin() -> Result<Maintenance, String> {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name = wide(r"Global\mdfan-file-maintenance");
        // SAFETY: the name is NUL-terminated; a non-null result is a new handle we own.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let error = unsafe { GetLastError() };
        if handle.is_null() {
            return Err("The maintenance lock is unavailable.".into());
        }
        let handle = Maintenance { _mutex: unsafe { OwnedHandle::from_raw_handle(handle as RawHandle) } };
        if error == ERROR_ALREADY_EXISTS {
            return Err("Another mdfan maintenance operation is active.".into());
        }
        Ok(handle)
    }
}

/// Everything after the helper knows its protected installation folder. Each step that fails
/// before the engine is stopped leaves the engine and PawnIO as they were.
fn install_in(root: &Path) -> Report {
    let stopped = |why: String| Report::failed(format!("PawnIO was not installed: {why}"));
    if let Err(error) = update::ensure_setup_idle() {
        return stopped(error);
    }
    let release = match fetch_release() {
        Ok(release) => release,
        Err(error) => return stopped(error),
    };
    let before = installed();
    match decide(&before, release.version) {
        Decision::Offer { .. } => {}
        Decision::Current => return Report { ok: true, exit: None, message: format!("PawnIO {} is already installed.", release.version) },
        Decision::TooOld => return stopped(format!("the installed PawnIO is older than {}, which its installer cannot update in place. Install PawnIO {} from pawnio.eu.", upgrade_floor(), release.version)),
        Decision::Unreadable => return stopped("the installed PawnIO version could not be read.".into()),
    }
    let staged = match stage(root, &release) {
        Ok(staged) => staged,
        Err(error) => return stopped(error),
    };
    let setup = staged.path().join(ASSET);
    let engine = root.join("mdfan-engine.exe");
    // Read before the stop: only an engine that was there is started again afterwards.
    let engine_before = engine_before();
    let maintenance = match Maintenance::begin() {
        Ok(lock) => lock,
        Err(error) => return stopped(error),
    };
    // The same hand-back Setup uses: the engine returns every fan to the BIOS and exits, and the
    // durable record must be clear before anything changes the driver.
    match run(&engine, "stop --quiet", root, staged.path()) {
        Ok(0) => {}
        Ok(_) | Err(_) => return stopped("the engine could not be stopped. See the engine log.".into()),
    }
    if fanctl_core::ownership::pending().ok() != Some(0) {
        return stopped("the BIOS hand-back is unconfirmed. Run the installed recovery tool (fanctl-poc release all), then start the engine from Overview.".into());
    }
    let exit = run(&setup, INSTALL_ARGS, staged.path(), staged.path());
    drop(maintenance);
    let after = installed();
    let engine_started = restarts(engine_before, &after).then(|| run(&engine, "install --quiet", root, staged.path()).ok() == Some(0));
    drop(staged);
    outcome(release.version, &before, exit, &after, engine_before, engine_started)
}

/// What the engine was doing before the helper stopped it, as the window's Overview reads it:
/// a status block fresh within the grace for the longest allowed poll interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineBefore {
    /// No fresh block: not running, or it stopped.
    Off,
    /// Running with the fans on BIOS control until it resumes.
    Paused,
    /// Any other live state: running, starting, a refused config, or a hardware failure.
    Alive,
}

/// The config's longest poll interval, so a slow but live engine is not taken for a stopped one.
const MAX_POLL_MS: u32 = 5_000;

fn engine_before() -> EngineBefore {
    use crate::logic::{EngineView, engine_view, unix_now_ms};
    use crate::shm::StatusSource;
    let block = crate::shm::ShmStatus::new(fanctl_core::board::BoardIdentity::from_strings("", "")).poll();
    match engine_view(block.as_ref(), unix_now_ms(), MAX_POLL_MS) {
        EngineView::Off => EngineBefore::Off,
        EngineView::Paused(_) => EngineBefore::Paused,
        _ => EngineBefore::Alive,
    }
}

/// The engine starts again only if it was there before and PawnIO is still installed.
fn restarts(before: EngineBefore, after: &Installed) -> bool {
    before != EngineBefore::Off && *after != Installed::Missing
}

/// The report for an installer run, from what was installed before and after it.
fn outcome(
    release: Version,
    before: &Installed,
    exit: Result<u32, String>,
    after: &Installed,
    engine_before: EngineBefore,
    engine_started: Option<bool>,
) -> Report {
    let code = exit.as_ref().ok().copied();
    let installed_now = matches!(after, Installed::Version(v) if *v >= release);
    let ran_ok = matches!(code, Some(0 | RESTART_REQUIRED));
    let mut message = match (&exit, after) {
        (_, Installed::Missing) => {
            let how = match &exit {
                Ok(code) => format!("exited with code {code}"),
                Err(error) => format!("could not run ({error})"),
            };
            return Report {
                ok: false,
                exit: code,
                message: format!("The PawnIO installer {how} and PawnIO is not installed now. The fans stay under BIOS control; install PawnIO from pawnio.eu, then start the engine from Overview."),
            };
        }
        _ if ran_ok && installed_now => format!("PawnIO {release} is installed."),
        (Err(error), _) => format!("The PawnIO installer could not run ({error})."),
        (Ok(code), _) if !ran_ok => format!("The PawnIO installer failed with code {code}."),
        _ => "The PawnIO installer finished, but PawnIO is still not updated.".to_owned(),
    };
    if !(ran_ok && installed_now) {
        message += &match (after, before) {
            (Installed::Version(v), _) => format!(" PawnIO {v} is still installed."),
            (_, Installed::Version(v)) => format!(" PawnIO {v} was installed before."),
            _ => String::new(),
        };
    }
    if code == Some(RESTART_REQUIRED) {
        message += " Restart Windows to finish.";
    }
    match (engine_before, engine_started) {
        (_, Some(false)) => message += " The engine did not start again: start it from Overview, and see the engine log.",
        // The engine starts unpaused: a pause from the tray or the window lasts until it exits.
        (EngineBefore::Paused, Some(true)) => message += " The engine was paused and now runs again; pause it from Overview if you want.",
        (EngineBefore::Off, _) => message += " The engine was not running, so it stays stopped.",
        _ => {}
    }
    Report { ok: ran_ok && installed_now && engine_started != Some(false), exit: code, message }
}

/// Downloads the release's installer into a new directory under the protected installation and
/// checks it there. It is also the `TEMP` of the programs the helper starts, and is removed with
/// what they left in it when the result drops.
fn stage(root: &Path, release: &Release) -> Result<tempfile::TempDir, String> {
    let url = download_url(&release.tag);
    let bytes = mdshared_fetch::fetch_file("mdfan", &url, release.size as usize, Duration::from_secs(180))
        .map_err(|e| format!("the download failed. {e}"))?;
    let dir = tempfile::Builder::new().prefix("pawnio-").tempdir_in(root).map_err(|e| e.to_string())?;
    let path = dir.path().join(ASSET);
    fs::write(&path, bytes).map_err(|e| e.to_string())?;
    verify(&path, release)?;
    Ok(dir)
}

/// Size and digest from the release, then the Authenticode signature, its signer and the
/// file's product version.
fn verify(path: &Path, release: &Release) -> Result<(), String> {
    let read_error = |err: std::io::Error| format!("the download could not be read. {err}");
    if path.metadata().map_err(read_error)?.len() != release.size {
        return Err("the download does not match the release size.".into());
    }
    if let Some(sha256) = &release.sha256
        && !mdshared_app::update::verify_sha256_file(path, sha256).map_err(read_error)?
    {
        return Err("the download does not match the release checksum.".into());
    }
    let subject = authenticode::verify(path)?;
    if !signer_matches(&subject) {
        return Err(format!("the installer is signed by an unexpected publisher ({subject})."));
    }
    match authenticode::product_version(path) {
        Some(version) if version >= release.version => Ok(()),
        Some(version) => Err(format!("the installer reports version {version}, older than the release {}.", release.version)),
        None => Err("the installer has no readable product version.".into()),
    }
}

/// Splits a subject from `CertNameToStrW(CERT_X500_NAME_STR | CERT_NAME_STR_CRLF_FLAG)` into
/// attributes: RDNs end at CR LF and multi-valued ones join with " + ", outside quotes; a
/// quoted value doubles its quotes.
fn subject_attributes(subject: &str) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = subject.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                current.push('"');
            }
            '"' => quoted = !quoted,
            '\r' | '\n' if !quoted => {
                parts.push(std::mem::take(&mut current));
            }
            ' ' if !quoted && current.ends_with(" +") => {
                current.truncate(current.len() - 2);
                parts.push(std::mem::take(&mut current));
            }
            c => current.push(c),
        }
    }
    parts.push(current);
    parts.into_iter().filter_map(|part| {
        let (key, value) = part.split_once('=')?;
        Some((key.trim().to_owned(), value.to_owned()))
    }).collect()
}

/// Exactly one CN, namazso.eu, and exactly one O, namazso.
fn signer_matches(subject: &str) -> bool {
    let attributes = subject_attributes(subject);
    let only = |key: &str, want: &str| {
        let mut values = attributes.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key));
        matches!((values.next(), values.next()), (Some((_, value)), None) if value == want)
    };
    only("CN", SIGNER_CN) && only("O", SIGNER_O)
}

mod authenticode {
    use std::path::Path;

    use super::{HWND, INVALID_HANDLE_VALUE, Version, wide};
    use windows_sys::Win32::Foundation::{CERT_E_REVOCATION_FAILURE, CERT_E_REVOKED, CRYPT_E_REVOCATION_OFFLINE, CRYPT_E_REVOKED, TRUST_E_NOSIGNATURE};
    use windows_sys::Win32::Security::Cryptography::{CERT_NAME_STR_CRLF_FLAG, CERT_X500_NAME_STR, CertNameToStrW, X509_ASN_ENCODING};
    use windows_sys::Win32::Security::WinTrust::{
        WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE,
        WTD_DISABLE_MD2_MD4, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE,
        WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
    };
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW};

    /// Verifies the file's embedded Authenticode signature against the machine's trusted roots,
    /// with revocation checked for every certificate but the root, and returns the signing leaf
    /// certificate's subject. Unknown revocation status (no network to the CA) is a failure.
    pub fn verify(path: &Path) -> Result<String, String> {
        let file_path = wide(&path.to_string_lossy());
        let mut file = WINTRUST_FILE_INFO {
            cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: file_path.as_ptr(),
            ..Default::default()
        };
        let mut data = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let no_ui = INVALID_HANDLE_VALUE as HWND;
        // SAFETY: `data` and `file` outlive both calls; the state is closed below on every path.
        let status = unsafe { WinVerifyTrust(no_ui, &mut action, (&raw mut data).cast()) };
        let subject = if status == 0 { unsafe { signer_subject(data.hWVTStateData) } } else { Err(trust_error(status)) };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe { WinVerifyTrust(no_ui, &mut action, (&raw mut data).cast()) };
        subject
    }

    fn trust_error(status: i32) -> String {
        match status {
            TRUST_E_NOSIGNATURE => "the installer is not signed.".into(),
            CERT_E_REVOKED | CRYPT_E_REVOKED => "the installer's signing certificate is revoked.".into(),
            CERT_E_REVOCATION_FAILURE | CRYPT_E_REVOCATION_OFFLINE =>
                "Windows could not check whether the installer's certificate is revoked. Try again later.".into(),
            status => format!("the installer's signature is not valid (0x{:08X}).", status as u32),
        }
    }

    /// The leaf (index 0) of the first signer's chain, as built by the verification above.
    unsafe fn signer_subject(state: windows_sys::Win32::Foundation::HANDLE) -> Result<String, String> {
        let missing = || "the installer's signer could not be read.".to_owned();
        let provider = unsafe { WTHelperProvDataFromStateData(state) };
        if provider.is_null() { return Err(missing()); }
        let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, 0, 0) };
        if signer.is_null() || unsafe { (*signer).csCertChain } == 0 || unsafe { (*signer).pasCertChain }.is_null() {
            return Err(missing());
        }
        let cert = unsafe { (*(*signer).pasCertChain).pCert };
        if cert.is_null() || unsafe { (*cert).pCertInfo }.is_null() { return Err(missing()); }
        let name = unsafe { &(*(*cert).pCertInfo).Subject };
        let flags = CERT_X500_NAME_STR | CERT_NAME_STR_CRLF_FLAG;
        let len = unsafe { CertNameToStrW(X509_ASN_ENCODING, name, flags, std::ptr::null_mut(), 0) };
        if len <= 1 { return Err(missing()); }
        let mut buffer = vec![0u16; len as usize];
        let written = unsafe { CertNameToStrW(X509_ASN_ENCODING, name, flags, buffer.as_mut_ptr(), len) };
        let end = buffer[..written.saturating_sub(1) as usize].iter().position(|&c| c == 0).unwrap_or(written.saturating_sub(1) as usize);
        String::from_utf16(&buffer[..end]).map_err(|_| missing())
    }

    /// The fixed version resource's product version (read as data; nothing is run).
    pub fn product_version(path: &Path) -> Option<Version> {
        let file = wide(&path.to_string_lossy());
        let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), std::ptr::null_mut()) };
        if size == 0 { return None; }
        let mut block = vec![0u8; size as usize];
        // SAFETY: the buffer is `size` bytes; VerQueryValueW points into it.
        if unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, block.as_mut_ptr().cast()) } == 0 { return None; }
        let root = wide("\\");
        let mut info: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(block.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) } == 0
            || info.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return None;
        }
        let fixed = unsafe { std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>()) };
        if fixed.dwSignature != 0xFEEF_04BD { return None; }
        let part = |value: u32, shift: u32| (value >> shift) as u16;
        Some(Version([
            part(fixed.dwProductVersionMS, 16), part(fixed.dwProductVersionMS, 0),
            part(fixed.dwProductVersionLS, 16), part(fixed.dwProductVersionLS, 0),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helpers_programs_get_only_the_system_environment() {
        use fanctl_core::child_env::{assert_clean, envs_of};
        let root = Path::new(r"C:\Program Files\mdfan");
        let staged = root.join("pawnio-x");
        let extra = ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"];
        for (program, args, dir) in [
            (root.join("mdfan-engine.exe"), "stop --quiet", root),
            (staged.join(ASSET), INSTALL_ARGS, staged.as_path()),
            (root.join("mdfan-engine.exe"), "install --quiet", root),
        ] {
            let command = helper_command(&program, args, dir, &staged).unwrap();
            assert_clean(&command, &extra);
            assert_eq!(command.get_program(), program.as_os_str());
            assert_eq!(command.get_current_dir(), Some(dir));
            let envs = envs_of(&command);
            for name in ["TEMP", "TMP"] {
                assert!(envs.iter().any(|(k, v)| k == name && v.as_deref() == Some(staged.as_os_str())), "{name}");
            }
        }
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn release_json(tag: &str, assets: &str) -> String {
        format!(r#"{{"tag_name":"{tag}","draft":false,"prerelease":false,"body":"notes","assets":[{assets}]}}"#)
    }

    fn asset(tag: &str, size: u64, digest: &str) -> String {
        format!(r#"{{"name":"PawnIO_setup.exe","size":{size},"digest":{digest},"browser_download_url":"https://github.com/namazso/PawnIO.Setup/releases/download/{tag}/PawnIO_setup.exe"}}"#)
    }

    const DIGEST: &str = r#""sha256:1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032""#;

    #[test]
    fn versions_parse_like_setup_and_compare_numerically() {
        assert_eq!(v("2.2.0"), v("2.2.0.0"));
        assert_eq!(v(" 2 "), v("2.0.0.0"));
        assert!(v("2.10.0") > v("2.9.9.9"));
        assert!(v("2.2.0.1") > v("2.2.0"));
        assert_eq!(v("65535.0.0.0").to_string(), "65535.0.0");
        assert_eq!(v("2.2.0.0").to_string(), "2.2.0");
        assert_eq!(v("2.2.0.7").to_string(), "2.2.0.7");
        for bad in ["", "2.", ".2", "2..0", "1.2.3.4.5", "v2.2.0", "2.2.0-rc1", "65536", "000001", "2,2", "+2"] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert_eq!(upgrade_floor(), v("2.1.0"));
    }

    #[test]
    fn the_release_json_names_the_version_size_and_digest() {
        let json = release_json("2.3.0", &asset("2.3.0", 3_410_960, DIGEST));
        let release = parse_release(json.as_bytes()).unwrap();
        assert_eq!(release.version, v("2.3.0"));
        assert_eq!(release.size, 3_410_960);
        assert_eq!(release.sha256.as_deref(), Some("1f519a22e47187f70a1379a48ca604981c4fcf694f4e65b734aaa74a9fba3032"));
        let no_digest = release_json("2.3.0", &asset("2.3.0", 10, "null"));
        assert_eq!(parse_release(no_digest.as_bytes()).unwrap().sha256, None);
    }

    #[test]
    fn unexpected_releases_are_refused() {
        let other = r#"{"name":"PawnIO_setup.zip","size":1,"browser_download_url":"https://example.com/x"}"#;
        for json in [
            "not json".to_owned(),
            release_json("v2.3.0", &asset("v2.3.0", 10, DIGEST)),
            release_json("2.3.0", other),
            release_json("2.3.0", &format!("{},{}", asset("2.3.0", 10, DIGEST), asset("2.3.0", 10, DIGEST))),
            release_json("2.3.0", &asset("2.2.0", 10, DIGEST)).replace("download/2.2.0", "download/2.3.0/../2.2.0"),
            release_json("2.3.0", &asset("2.3.0", 10, DIGEST)).replace("github.com/namazso", "github.com/someone"),
            release_json("2.3.0", &asset("2.3.0", 0, DIGEST)),
            release_json("2.3.0", &asset("2.3.0", MAX_SETUP_BYTES + 1, DIGEST)),
            release_json("2.3.0", &asset("2.3.0", 10, r#""md5:abc""#)),
            release_json("2.3.0", &asset("2.3.0", 10, DIGEST)).replace(r#""prerelease":false"#, r#""prerelease":true"#),
        ] {
            assert!(parse_release(json.as_bytes()).is_err(), "{json}");
        }
    }

    #[test]
    fn only_a_strictly_newer_release_is_offered() {
        let release = v("2.3.0");
        assert_eq!(decide(&Installed::Missing, release), Decision::Offer { missing: true });
        assert_eq!(decide(&Installed::Version(v("2.2.0.0")), release), Decision::Offer { missing: false });
        assert_eq!(decide(&Installed::Version(v("2.1.0")), release), Decision::Offer { missing: false });
        assert_eq!(decide(&Installed::Version(v("2.3.0.0")), release), Decision::Current);
        assert_eq!(decide(&Installed::Version(v("2.4.0")), release), Decision::Current);
        assert_eq!(decide(&Installed::Version(v("2.0.9")), release), Decision::TooOld);
        assert_eq!(decide(&Installed::Unreadable, release), Decision::Unreadable);
        let check = Check { installed: Installed::Version(v("2.2.0")), release: Err("offline".into()) };
        assert_eq!((check.decision(), check.offer()), (None, None));
        let check = Check { installed: Installed::Missing, release: Ok(Release { version: release, tag: "2.3.0".into(), size: 1, sha256: None }) };
        assert_eq!(check.offer(), Some(release));
    }

    #[test]
    fn only_the_official_signer_is_accepted() {
        let official = "E=admin@namazso.eu\r\nCN=namazso.eu\r\nO=namazso\r\nL=Debrecen\r\nC=HU";
        assert!(signer_matches(official));
        assert!(signer_matches("C=AT\r\nO=namazso\r\nCN=namazso.eu"));
        for subject in [
            "CN=namazso.eu",
            "O=namazso",
            "CN=evil.example\r\nO=namazso",
            "CN=namazso.eu\r\nO=namazso2",
            "CN=namazso.eu\r\nO=\"namazso\r\nCN=namazso.eu\"",
            "CN=namazso.eu\r\nCN=other\r\nO=namazso",
            "CN=namazso.eu + CN=other\r\nO=namazso",
            "CN=\"namazso.eu, O=namazso\"",
            "CN=Namazso.eu\r\nO=namazso",
            "",
        ] {
            assert!(!signer_matches(subject), "{subject:?}");
        }
        assert_eq!(subject_attributes("O=\"a \"\"b\"\", c\" + CN=d"), [("O".into(), "a \"b\", c".into()), ("CN".into(), "d".into())]);
    }

    #[test]
    fn reports_round_trip_and_say_what_happened() {
        let report = Report { ok: false, exit: Some(1603), message: "line one\r\nline two".into() };
        let text = report.to_text(42);
        assert_eq!(Report::parse(&text).unwrap(), Report { message: "line one  line two".into(), ..report });
        assert!(text.contains("at=42"));
        assert!(Report::parse_since(&text, 42).is_some());
        assert!(Report::parse_since(&text, 43).is_none(), "an older record is not this attempt's");
        assert!(Report::parse_since("ok=1\r\nexit=\r\nmessage=x\r\n", 0).is_none());
        assert_ne!(update::record_fingerprint(&text), update::record_fingerprint(&report_text_at(43)));
        assert_eq!(Report::parse("ok=1\r\nexit=\r\nmessage=Done\r\n").unwrap().exit, None);
        for bad in ["", "ok=2\r\nexit=\r\nmessage=x", "ok=1\r\nexit=x\r\nmessage=x", "ok=1\r\nexit=0\r\nmessage="] {
            assert_eq!(Report::parse(bad), None, "{bad:?}");
        }
        let restart = Report { ok: true, exit: Some(3010), message: "x".into() };
        assert!(restart.restart() && restart.worth_showing_at_start());
        assert!(!Report { ok: true, exit: Some(0), message: "x".into() }.worth_showing_at_start());
        assert!(Report::failed("x").worth_showing_at_start());
    }

    fn report_text_at(at: u64) -> String {
        Report { ok: false, exit: Some(1603), message: "line one\r\nline two".into() }.to_text(at)
    }

    #[test]
    fn outcomes_cover_success_restart_failure_and_a_removed_driver() {
        use EngineBefore::{Alive, Off, Paused};
        let release = v("2.3.0");
        let old = Installed::Version(v("2.2.0"));
        let new = Installed::Version(v("2.3.0.0"));
        let ok = outcome(release, &old, Ok(0), &new, Alive, Some(true));
        assert!(ok.ok && ok.message == "PawnIO 2.3.0 is installed.", "{ok:?}");
        let restart = outcome(release, &old, Ok(3010), &new, Alive, Some(true));
        assert!(restart.ok && restart.restart() && restart.message.contains("Restart Windows"), "{restart:?}");
        let failed = outcome(release, &old, Ok(1603), &old, Alive, Some(true));
        assert!(!failed.ok && failed.exit == Some(1603), "{failed:?}");
        assert!(failed.message.contains("code 1603") && failed.message.contains("2.2.0 is still installed"), "{failed:?}");
        let unchanged = outcome(release, &old, Ok(0), &old, Alive, Some(true));
        assert!(!unchanged.ok && unchanged.message.contains("still not updated"), "{unchanged:?}");
        let not_run = outcome(release, &old, Err("access denied".into()), &old, Alive, Some(true));
        assert!(!not_run.ok && not_run.exit.is_none() && not_run.message.contains("access denied"), "{not_run:?}");
        let gone = outcome(release, &old, Ok(5), &Installed::Missing, Alive, None);
        assert!(!gone.ok && gone.message.contains("BIOS control") && gone.message.contains("code 5"), "{gone:?}");
        let no_engine = outcome(release, &old, Ok(0), &new, Alive, Some(false));
        assert!(!no_engine.ok && no_engine.message.contains("did not start again"), "{no_engine:?}");
        let was_off = outcome(release, &old, Ok(0), &new, Off, None);
        assert!(was_off.ok && was_off.message == "PawnIO 2.3.0 is installed. The engine was not running, so it stays stopped.", "{was_off:?}");
        let failed_off = outcome(release, &old, Ok(1603), &old, Off, None);
        assert!(!failed_off.ok && failed_off.message.ends_with("so it stays stopped."), "{failed_off:?}");
        let was_paused = outcome(release, &old, Ok(0), &new, Paused, Some(true));
        assert!(was_paused.ok && was_paused.message.contains("was paused and now runs again"), "{was_paused:?}");
        let gone_off = outcome(release, &old, Ok(5), &Installed::Missing, Off, None);
        assert_eq!(gone_off, gone, "a removed driver reads the same whatever the engine did");
    }

    #[test]
    fn only_an_engine_that_was_there_starts_again() {
        let new = Installed::Version(v("2.3.0"));
        assert!(restarts(EngineBefore::Alive, &new));
        assert!(restarts(EngineBefore::Paused, &new));
        assert!(restarts(EngineBefore::Alive, &Installed::Unreadable));
        assert!(!restarts(EngineBefore::Off, &new));
        assert!(!restarts(EngineBefore::Alive, &Installed::Missing));
        assert!(!restarts(EngineBefore::Paused, &Installed::Missing));
    }

    /// Checks the real installer's signature, signer and version without running it. Point
    /// `MDFAN_PAWNIO_SETUP` at a downloaded `PawnIO_setup.exe`, or keep the one
    /// `tools/get-pawnio.ps1` caches; needs the network for the revocation check.
    #[test]
    #[ignore]
    fn the_official_installer_passes_the_checks() {
        let cached = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../installer/cache/PawnIO_setup-2.2.0.exe");
        let path = std::env::var_os("MDFAN_PAWNIO_SETUP").map_or(cached, Into::into);
        let subject = authenticode::verify(&path).unwrap();
        assert!(signer_matches(&subject), "{subject}");
        assert_eq!(authenticode::product_version(&path), Some(v("2.2.0")));
        let release = Release { version: v("2.2.0"), tag: "2.2.0".into(), size: path.metadata().unwrap().len(), sha256: None };
        verify(&path, &release).unwrap();
        let newer = Release { version: v("2.2.1"), ..release };
        assert!(verify(&path, &newer).unwrap_err().contains("older than the release"));
    }
}
