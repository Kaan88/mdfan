//! The environment of programs mdfan starts with administrator rights.
//!
//! An elevated process inherits the environment of the unelevated user who started it, and the
//! user can set those variables for their own account (`PSModulePath`, `COR_PROFILER`,
//! `__COMPAT_LAYER`, `TEMP` and the like). The engine's logon task and the window's elevated
//! helpers therefore start every program with an environment built here from the system
//! itself: the Windows and system folders, the machine's program folders and a fixed `PATH`.
//! Nothing is copied from the caller's environment.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemInfo, GetWindowsDirectoryW, SYSTEM_INFO};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesCommon,
    FOLDERID_ProgramFilesCommonX64, FOLDERID_ProgramFilesCommonX86, FOLDERID_ProgramFilesX64, FOLDERID_ProgramFilesX86,
    FOLDERID_RoamingAppData, SHGetKnownFolderPath,
};

/// Every variable a child can receive. Anything else, from whatever source, stays out.
pub const ALLOWED: &[&str] = &[
    "SystemRoot", "windir", "SystemDrive", "ComSpec", "PATH", "PATHEXT", "OS", "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles",
    "CommonProgramFiles(x86)", "CommonProgramW6432", "PSModulePath", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP",
    "TMP",
];

/// Windows' own default.
const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC";

/// What the system says about itself, for the variables in [`ALLOWED`].
#[derive(Clone, Debug)]
pub struct Machine {
    pub windows: PathBuf,
    pub system: PathBuf,
    pub processors: u32,
    /// Machine-wide program folders (`ProgramFiles` and the like), as Windows names them.
    pub folders: Vec<(&'static str, PathBuf)>,
    /// The running account's `USERPROFILE`, `APPDATA` and `LOCALAPPDATA`, from its token.
    pub profile: Vec<(&'static str, PathBuf)>,
}

impl Machine {
    /// Reads the folders from Windows (`GetWindowsDirectoryW`, `GetSystemDirectoryW`,
    /// `SHGetKnownFolderPath`), never from an environment variable. A known folder Windows does
    /// not report is left out.
    pub fn query() -> io::Result<Machine> {
        let windows = windows_dir().ok_or_else(|| io::Error::other("the Windows folder could not be found"))?;
        let system = system_dir().ok_or_else(|| io::Error::other("the system folder could not be found"))?;
        let known = |list: &[(&'static str, &windows_sys::core::GUID)]| -> Vec<(&'static str, PathBuf)> {
            list.iter().filter_map(|&(name, id)| Some((name, known_folder(id)?))).collect()
        };
        let mut info = SYSTEM_INFO::default();
        // SAFETY: fills the struct it is given.
        unsafe { GetSystemInfo(&mut info) };
        Ok(Machine {
            windows,
            system,
            processors: info.dwNumberOfProcessors.max(1),
            folders: known(&[
                ("ProgramData", &FOLDERID_ProgramData),
                ("ProgramFiles", &FOLDERID_ProgramFiles),
                ("ProgramFiles(x86)", &FOLDERID_ProgramFilesX86),
                ("ProgramW6432", &FOLDERID_ProgramFilesX64),
                ("CommonProgramFiles", &FOLDERID_ProgramFilesCommon),
                ("CommonProgramFiles(x86)", &FOLDERID_ProgramFilesCommonX86),
                ("CommonProgramW6432", &FOLDERID_ProgramFilesCommonX64),
            ]),
            profile: known(&[
                ("USERPROFILE", &FOLDERID_Profile),
                ("APPDATA", &FOLDERID_RoamingAppData),
                ("LOCALAPPDATA", &FOLDERID_LocalAppData),
            ]),
        })
    }

    /// The variables every child gets. `PATH` holds only folders under the system folder.
    pub fn base(&self) -> Vec<(&'static str, OsString)> {
        let system = &self.system;
        let path = std::env::join_paths([system.clone(), system.join("Wbem"), system.join(r"WindowsPowerShell\v1.0")])
            .unwrap_or_else(|_| system.clone().into_os_string());
        let mut vars = vec![
            ("SystemRoot", self.windows.clone().into_os_string()),
            ("windir", self.windows.clone().into_os_string()),
        ];
        if let Some(std::path::Component::Prefix(drive)) = self.windows.components().next() {
            vars.push(("SystemDrive", drive.as_os_str().to_owned()));
        }
        vars.extend([
            ("ComSpec", system.join("cmd.exe").into_os_string()),
            ("PATH", path),
            ("PATHEXT", PATHEXT.into()),
            ("OS", "Windows_NT".into()),
            ("PROCESSOR_ARCHITECTURE", processor_architecture().into()),
            ("NUMBER_OF_PROCESSORS", self.processors.to_string().into()),
        ]);
        vars.extend(self.folders.iter().map(|(name, dir)| (*name, dir.clone().into_os_string())));
        vars
    }

    /// For a program that installs or logs as the account: its profile folders, and `TEMP` and
    /// `TMP` set to `temp`, a folder only administrators can write.
    pub fn installer(&self, temp: &Path) -> Vec<(&'static str, OsString)> {
        let mut vars: Vec<_> = self.profile.iter().map(|(name, dir)| (*name, dir.clone().into_os_string())).collect();
        vars.extend([("TEMP", temp.as_os_str().to_owned()), ("TMP", temp.as_os_str().to_owned())]);
        vars
    }

    /// Windows PowerShell's own module folder, so no module comes from a folder the user picked.
    pub fn powershell_modules(&self) -> (&'static str, OsString) {
        ("PSModulePath", self.system.join(r"WindowsPowerShell\v1.0\Modules").into_os_string())
    }
}

/// The value Windows gives this process's architecture.
fn processor_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "ARM64",
        "x86" => "x86",
        _ => "AMD64",
    }
}

/// A child process for a fixed program with only [`Machine::base`] in its environment, started
/// in the system folder.
pub fn system_command(program: &Path) -> io::Result<Command> {
    let machine = Machine::query()?;
    let mut command = Command::new(program);
    command.env_clear().current_dir(&machine.system).envs(machine.base());
    Ok(command)
}

/// System32's Windows PowerShell under [`system_command`], without profiles or prompts and with
/// only its own module folder. The caller adds `-Command` and the script.
pub fn powershell_command() -> io::Result<Command> {
    let machine = Machine::query()?;
    let mut command = system_command(&machine.system.join(r"WindowsPowerShell\v1.0\powershell.exe"))?;
    let (name, value) = machine.powershell_modules();
    command.env(name, value).args(["-NoProfile", "-NonInteractive"]);
    Ok(command)
}

/// Adds [`Machine::installer`] to a command built by [`system_command`] or
/// [`powershell_command`]. `temp` must be an absolute path to a folder only administrators can
/// write; Setup unpacks and runs its own code from there.
pub fn for_installer<'a>(command: &'a mut Command, temp: &Path) -> io::Result<&'a mut Command> {
    if !temp.is_absolute() {
        return Err(io::Error::other("the temporary folder for an installer must be absolute"));
    }
    Ok(command.envs(Machine::query()?.installer(temp)))
}

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    let mut path: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: the out pointer receives a string the shell allocates; it is freed below either way.
    let result = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) };
    let folder = (result >= 0 && !path.is_null()).then(|| {
        // SAFETY: on success the string is NUL-terminated.
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        PathBuf::from(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path, len) }))
    });
    // SAFETY: the shell's allocation (or null), freed once.
    unsafe { CoTaskMemFree(path.cast()) };
    folder.filter(|dir| dir.is_absolute())
}

fn folder(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer and its length match; the call writes at most that many characters.
    let len = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (len > 0 && len < buffer.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

/// `C:\Windows\System32`, from the system, not from the environment.
pub fn system_dir() -> Option<PathBuf> {
    folder(GetSystemDirectoryW)
}

/// `C:\Windows`, from the system.
pub fn windows_dir() -> Option<PathBuf> {
    folder(GetWindowsDirectoryW)
}

/// Test support: the names and values a command sets, with names upper-cased. A command built
/// here sets every base variable, so a command built some other way fails [`assert_clean`].
pub fn envs_of(command: &Command) -> Vec<(String, Option<OsString>)> {
    command.get_envs().map(|(k, v)| (k.to_string_lossy().to_ascii_uppercase(), v.map(ToOwned::to_owned))).collect()
}

/// Test support: panics unless `command` sets exactly the base variables of this machine plus
/// the `extra` names, all of them in [`ALLOWED`] or named by the caller.
pub fn assert_clean(command: &Command, extra: &[&str]) {
    let machine = Machine::query().unwrap();
    let mut expected: Vec<String> =
        machine.base().iter().map(|(k, _)| *k).chain(extra.iter().copied()).map(str::to_ascii_uppercase).collect();
    let mut names: Vec<String> = envs_of(command).into_iter().map(|(k, _)| k).collect();
    expected.sort();
    names.sort();
    assert_eq!(names, expected, "{:?}", command.get_program());
    for (name, value) in envs_of(command) {
        assert!(value.is_some(), "{name} is removed rather than set");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> Machine {
        Machine {
            windows: PathBuf::from(r"D:\Win"),
            system: PathBuf::from(r"D:\Win\System32"),
            processors: 8,
            folders: vec![("ProgramFiles", PathBuf::from(r"D:\Program Files"))],
            profile: vec![("LOCALAPPDATA", PathBuf::from(r"D:\Users\a\AppData\Local"))],
        }
    }

    #[test]
    fn the_environment_holds_only_allowed_names_and_system_values() {
        let machine = fake();
        let temp = Path::new(r"D:\Program Files\mdfan\update-x");
        let mut vars = machine.base();
        vars.extend(machine.installer(temp));
        vars.push(machine.powershell_modules());
        for (name, _) in &vars {
            assert!(ALLOWED.contains(name), "{name}");
        }
        let get = |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| PathBuf::from(v));
        for path in std::env::split_paths(&get("PATH").unwrap()) {
            assert!(path.starts_with(&machine.system), "{}", path.display());
        }
        assert_eq!(get("PATH").unwrap().as_os_str(), r"D:\Win\System32;D:\Win\System32\Wbem;D:\Win\System32\WindowsPowerShell\v1.0");
        assert_eq!(get("TEMP").unwrap(), temp);
        assert_eq!(get("TMP").unwrap(), temp);
        assert_eq!(get("SystemDrive").unwrap().as_os_str(), "D:");
        assert_eq!(get("ComSpec").unwrap(), Path::new(r"D:\Win\System32\cmd.exe"));
        assert_eq!(get("PSModulePath").unwrap(), Path::new(r"D:\Win\System32\WindowsPowerShell\v1.0\Modules"));
        assert_eq!(get("NUMBER_OF_PROCESSORS").unwrap().as_os_str(), "8");
        for absent in ["__COMPAT_LAYER", "COR_PROFILER", "COR_ENABLE_PROFILING", "USERNAME", "HOME"] {
            assert!(!ALLOWED.iter().any(|a| a.eq_ignore_ascii_case(absent)), "{absent}");
        }
        // TEMP, the profile and PSModulePath are only added on request.
        assert!(machine.base().iter().all(|(k, _)| !["TEMP", "TMP", "LOCALAPPDATA", "PSModulePath"].contains(k)));
    }

    #[test]
    fn this_machine_reports_its_folders_without_the_environment() {
        let machine = Machine::query().unwrap();
        assert!(machine.system.starts_with(&machine.windows) && machine.system.join("cmd.exe").exists());
        assert!(machine.windows.join("explorer.exe").exists());
        let names: Vec<_> = machine.folders.iter().map(|(k, _)| *k).collect();
        assert!(names.contains(&"ProgramFiles") && names.contains(&"ProgramData"), "{names:?}");
        assert!(machine.profile.iter().any(|(k, _)| *k == "LOCALAPPDATA"));
    }

    #[test]
    fn commands_clear_the_callers_environment() {
        assert!(std::env::var_os("TEMP").is_some(), "the test process has a user environment");
        let system = system_dir().unwrap();
        let cmd = system_command(&system.join("cmd.exe")).unwrap();
        assert_clean(&cmd, &[]);
        assert_eq!(cmd.get_current_dir(), Some(system.as_path()));
        let mut powershell = powershell_command().unwrap();
        assert_clean(&powershell, &["PSModulePath"]);
        let args: Vec<_> = powershell.get_args().collect();
        assert_eq!(args, ["-NoProfile", "-NonInteractive"]);
        let temp = system.join("not-created");
        let extra = ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "PSModulePath"];
        assert_clean(for_installer(&mut powershell, &temp).unwrap(), &extra);
        assert!(for_installer(&mut system_command(&system.join("cmd.exe")).unwrap(), Path::new("rel")).is_err());
    }

    /// Runs `cmd /c set` and Windows PowerShell (read-only) to show nothing else gets through.
    #[test]
    fn system_programs_start_without_the_callers_environment() {
        let system = system_dir().unwrap();
        let output = system_command(&system.join("cmd.exe")).unwrap().args(["/d", "/c", "set"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_ascii_uppercase();
        assert!(text.contains("SYSTEMROOT=") && text.contains("WINDIR="), "{text}");
        for line in text.lines().filter(|line| line.contains('=')) {
            let name = line.split('=').next().unwrap();
            assert!(ALLOWED.iter().any(|a| a.eq_ignore_ascii_case(name)) || name == "PROMPT", "{name} reached the child");
        }
        for inherited in ["TEMP=", "TMP=", "USERPROFILE=", "PSMODULEPATH="] {
            assert!(!text.lines().any(|line| line.starts_with(inherited)), "{inherited} reached the child: {text}");
        }
        let output = powershell_command().unwrap()
            .args(["-Command", "$env:PSModulePath; [Environment]::GetFolderPath('ProgramFiles')"])
            .output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        assert!(lines.next().unwrap().ends_with(r"WindowsPowerShell\v1.0\Modules"), "{text}");
        assert!(lines.next().unwrap().ends_with("Program Files"), "{text}");
        // schtasks starts in it too (`/?` only prints its usage).
        assert!(system_command(&system.join("schtasks.exe")).unwrap().arg("/?").output().unwrap().status.success());
    }
}
