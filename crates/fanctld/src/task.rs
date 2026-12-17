//! The logon task that starts the engine elevated (`mdfan-engine install` / `uninstall`).
//!
//! It is registered from XML, not with plain `schtasks /Create` flags: those leave Task
//! Scheduler's defaults of a 72-hour time limit (the engine would be killed after three days),
//! no start on battery and below-normal priority.

use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::os::windows::process::CommandExt;

use fanctl_core::control::TASK_NAME;
use fanctl_core::signin::{self, SignIn};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The task: at this user's logon, elevated, no time limit, on battery too, normal priority,
/// never a second instance. If a run fails, Task Scheduler starts it again after a minute, at
/// most three times, so a crashed engine comes back and hands back the headers it recorded.
/// Deliberate exits (tray Exit, `stop`, `uninstall`, Setup, the end of the session) return 0
/// even when a header could not be handed back, so a restart never races the recovery tool; the
/// `PendingHeaders` record carries that failure. Only failures return 1: a failed timer, a
/// panic, or a start that could not get the writer lease or create its window. A second task instance is
/// never started while one runs (IgnoreNew).
fn task_xml(user: &str, exe: &str, mode: SignIn) -> String {
    let enabled = mode != SignIn::Off;
    let delay = match mode {
        SignIn::Off | SignIn::After(0) => String::new(),
        SignIn::After(s) => format!("\n      <Delay>PT{s}S</Delay>"),
    };
    let user = xml_escape(user);
    let exe = xml_escape(exe);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>mdfan: drives the fans from the engine at logon. Exit it from its tray icon to hand the fans back to the BIOS.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>{enabled}</Enabled>
      <UserId>{user}</UserId>{delay}
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe}"</Command>
    </Exec>
  </Actions>
</Task>
"#
    )
}

fn schtasks(args: &[&str]) -> Result<String, String> {
    // The full path: an elevated process must not pick up a schtasks.exe from its own folder.
    let exe = crate::win::system_dir()
        .ok_or_else(|| "the system folder could not be found".to_string())?
        .join("schtasks.exe");
    let output = crate::win::system_command(&exe)
        .map_err(|error| format!("schtasks could not be started: {error}"))?
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("schtasks could not be started: {error}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if output.status.success() { Ok(text.trim().to_string()) } else { Err(text.trim().to_string()) }
}

/// Setup embeds the same ACL policy. The script and its arguments never come from the user.
fn protected_principal(exe: &std::path::Path) -> Result<String, String> {
    let script = concat!(
        include_str!("../../../installer/check-install-tree.ps1"),
        "\n[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)",
        "\nGet-ProtectedEnginePath\n[Security.Principal.WindowsIdentity]::GetCurrent().User.Value"
    );
    let output = crate::win::powershell_command()
        .map_err(|error| format!("checking installation permissions: {error}"))?
        .args(["-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("checking installation permissions: {error}"))?;
    if !output.status.success() {
        return Err(format!("Installation permissions could not be verified: {}", String::from_utf8_lossy(&output.stderr)));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| "invalid installation path")?;
    let mut lines = text.lines();
    if lines.next().map(std::path::Path::new) != Some(exe) {
        return Err("Install the engine in the protected Program Files\\mdfan folder first.".into());
    }
    lines.next().filter(|sid| sid.starts_with("S-1-")).map(str::to_owned).ok_or("missing task owner SID".into())
}

// Always build a fresh definition from the protected executable and current SID.
// Never copy an action or arguments from the task being replaced.
fn register(exe: &std::path::Path, mode: SignIn) -> Result<(), String> {
    let xml = task_xml(&protected_principal(exe)?, &exe.to_string_lossy(), mode);
    // Keep the definition in the verified installation directory through scheduler registration.
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let file = exe.with_file_name(format!("mdfan-task-{random:016x}.xml"));
    // UTF-16 LE with a BOM, as the XML's declaration says.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut out| out.write_all(&bytes))
        .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
    let created = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &file.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&file);
    created?;
    if signin::read()? != Some(mode) {
        return Err("Task Scheduler did not confirm the sign-in setting.".into());
    }
    Ok(())
}

fn task_guard() -> Result<std::os::windows::io::OwnedHandle, String> {
    use fanctl_core::object_security::{Created, create_mutex};
    let Created::New(guard) = create_mutex(fanctl_core::ownership::MAINTENANCE_BARRIER)
        .map_err(|e| e.to_string())? else {
        return Err("Another maintenance operation is in progress.".into());
    };
    Ok(guard)
}

/// Only replace the task definition. Never stop, start or take ownership of hardware here.
pub fn change_signin(mode: SignIn) -> Result<String, String> {
    let _guard = task_guard()?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = signin::read()?.ok_or("The mdfan task is not installed.")?;
    if old != mode {
        register(&exe, mode)?;
    }
    Ok("Updated the sign-in trigger.".into())
}

fn install_mode(existing: Result<Option<SignIn>, String>) -> Result<SignIn, String> {
    Ok(existing?.unwrap_or(SignIn::After(0)))
}

/// First installation defaults to immediate. Setup also calls this on upgrades.
pub fn install() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    {
        // Serialize the read/replace pair, but release maintenance before engine startup.
        let _guard = task_guard()?;
        let mode = install_mode(signin::read())?;
        register(&exe, mode)?;
    }
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis() as u64;
    let old_pid = crate::shm::Section::latest().map(|block| block.pid);
    schtasks(&["/Run", "/TN", TASK_NAME])?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    loop {
        if let Some(result) = crate::shm::Section::latest().and_then(|block| startup_result(&block, old_pid, since)) {
            result?;
            break;
        }
        if std::time::Instant::now() >= deadline {
            // An engine still waiting for its hardware keeps retrying; say why it is not running yet.
            let waiting = crate::shm::Section::latest()
                .filter(|block| Some(block.pid) != old_pid && block.unix_ms >= since && block.message().starts_with(crate::opening::WAITING))
                .map(|block| format!(" {}", block.message()))
                .unwrap_or_default();
            return Err(format!("Task started but the engine did not confirm startup.{waiting}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(format!(
        "The mdfan task is installed and the engine is running.\n\nTask: \"{TASK_NAME}\"\nProgram: {}\n\nKeep the programs in this folder: the task starts them from here. The task runs elevated, so the safest place is a folder only administrators can change, such as one under Program Files.",
        exe.display()
    ))
}

pub(crate) fn startup_result(block: &fanctl_core::status::StatusBlock, previous: Option<u32>, since: u64) -> Option<Result<(), String>> {
    use fanctl_core::status::EngineState;
    if block.tick == 0 || block.pid == 0 || Some(block.pid) == previous || block.unix_ms < since { return None; }
    match block.state() {
        EngineState::Running if !block.message().is_empty() => Some(Err(format!("Engine reported a startup error: {}", block.message()))),
        EngineState::Running | EngineState::Paused => Some(Ok(())),
        EngineState::Starting => None,
        // Transient until the deadline: no configuration yet, or the desktop shell (and with it
        // the limited user token) has not started; the worker retries every second.
        // The hardware may still be coming up (the PawnIO service at logon); the engine retries.
        EngineState::Failed if block.message().contains("Waiting for the selected configuration.")
            || block.message().contains("desktop shell is unavailable")
            || block.message().starts_with(crate::opening::WAITING) => None,
        _ => Some(Err(format!("Engine refused startup: {}", block.message()))),
    }
}

/// Removes the task. The running engine is stopped first by the caller. A task that is already
/// gone (a failed install, an earlier uninstall) counts as removed; any other scheduler or
/// permission failure does not.
pub fn uninstall() -> Result<String, String> {
    let definition = crate::win::system_dir().map(|dir| dir.join("Tasks").join(TASK_NAME));
    let deleted = schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]);
    task_removed(deleted, || definition.ok_or_else(|| std::io::Error::other("no system folder"))?.try_exists())?;
    Ok("mdfan no longer starts at logon. No recorded hand-backs remain outstanding.".to_string())
}

/// Whether the task is gone: deleted now, or the delete failed because Task Scheduler has no
/// definition for it (its file under System32\Tasks is absent). Scheduler error text is
/// localized, so the file decides.
fn task_removed(deleted: Result<String, String>, present: impl FnOnce() -> std::io::Result<bool>) -> Result<(), String> {
    match deleted {
        Ok(_) => Ok(()),
        Err(error) => match present() {
            Ok(false) => Ok(()),
            Ok(true) => Err(error),
            Err(check) => Err(format!("{error} (checking the task definition: {check})")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_requires_fresh_telemetry_from_a_new_instance() {
        use fanctl_core::status::{EngineState, StatusBlock};
        let mut b = StatusBlock { pid: 42, tick: 1, unix_ms: 50, state: EngineState::Running as u32, ..Default::default() };
        assert!(startup_result(&b, Some(42), 1).is_none());
        assert!(startup_result(&b, None, 51).is_none());
        assert_eq!(startup_result(&b, Some(41), 50), Some(Ok(())));
        b.set_message("writing CPU_FAN failed");
        assert!(startup_result(&b, None, 50).unwrap().is_err());
        b.state = EngineState::Failed as u32;
        b.set_message("Configuration unavailable. Fans remain on BIOS control. Cannot access configurations with user rights: desktop shell is unavailable");
        assert!(startup_result(&b, None, 50).is_none(), "the shell may still be starting");
        b.set_message("Recovery needed: exit mdfan from the tray, then run `fanctl-poc release all` as administrator.");
        assert!(startup_result(&b, None, 50).unwrap().is_err(), "an unconfirmed header is a refusal");
        b.set_message("Waiting for the hardware (attempt 2, next in 2 s), no fan controlled: PawnIO could not be loaded.");
        assert!(startup_result(&b, None, 50).is_none(), "the engine retries the hardware");
        b.set_message("Unsupported board");
        assert!(startup_result(&b, None, 50).unwrap().unwrap_err().contains("Unsupported board"));
    }

    #[test]
    fn an_absent_task_counts_as_removed_and_other_failures_do_not() {
        assert_eq!(task_removed(Ok(String::new()), || panic!("not checked")), Ok(()));
        assert_eq!(task_removed(Err("ERROR: not found".into()), || Ok(false)), Ok(()));
        assert_eq!(task_removed(Err("ERROR: Access is denied.".into()), || Ok(true)), Err("ERROR: Access is denied.".into()));
        assert!(task_removed(Err("ERROR".into()), || Err(std::io::Error::other("denied"))).unwrap_err().contains("denied"));
    }

    #[test]
    fn upgrade_preserves_the_trigger_without_disabling_on_demand_starts() {
        assert_eq!(install_mode(Ok(None)), Ok(SignIn::After(0)));
        assert!(install_mode(Err("access denied".into())).is_err());
        for mode in [SignIn::Off, SignIn::After(0), SignIn::After(73)] {
            let xml = task_xml("user", "engine", install_mode(Ok(Some(mode))).unwrap());
            let (trigger, task) = xml.split_once("</LogonTrigger>").unwrap();
            assert_eq!(trigger.contains("<Enabled>false</Enabled>"), mode == SignIn::Off);
            assert_eq!(trigger.contains("<Delay>PT73S</Delay>"), mode == SignIn::After(73));
            assert!(task.contains("<Enabled>true</Enabled>"));
            assert!(task.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        }
    }

    #[test]
    fn the_task_has_no_time_limit_and_runs_elevated_at_logon() {
        let xml = task_xml("PC\\user", "C:\\Tools\\mdfan & co\\mdfan-engine.exe", SignIn::After(0));
        assert!(!xml.contains("<Delay>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>3</Count>\n    </RestartOnFailure>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<Command>\"C:\\Tools\\mdfan &amp; co\\mdfan-engine.exe\"</Command>"));
        assert_eq!(xml.matches("<UserId>PC\\user</UserId>").count(), 2);
    }

    /// The text of one Pascal routine in the installer's [Code] section.
    fn routine<'a>(code: &'a str, header: &str) -> &'a str {
        let start = code.find(header).unwrap_or_else(|| panic!("{header} is missing"));
        let body = &code[start..];
        &body[..body.find("\nend;").expect("routine end") + 5]
    }

    #[test]
    fn setup_and_uninstall_accept_the_default_destination_and_change_nothing_before_confirmation() {
        let script = include_str!("../../../installer/mdfan.iss");
        let code = &script[script.find("[Code]").unwrap()..];
        // Pascal strings are literal: a doubled backslash never matches a Windows path.
        assert!(!code.contains(r"\\"), "doubled backslash in a [Code] path");
        // One definition of the destination, used by DefaultDirName and by the check.
        assert_eq!(script.matches(r"{autopf}\mdfan").count(), 1);
        assert!(script.contains(r#"#define InstallDir "{autopf}\mdfan""#));
        assert!(script.contains("DefaultDirName={#InstallDir}"));
        let matches = routine(code, "function InstallDirMatches");
        assert!(matches.contains("CompareText(ExpandConstant('{app}'), ExpandConstant('{#InstallDir}')) = 0"));
        assert!(routine(code, "function TrustedInstallTree").contains("InstallDirMatches()"));
        assert!(routine(code, "function PrepareToInstall").contains("not InstallDirMatches()"));
        // 64-bit Setup: native PowerShell and working folder from {sys}.
        assert!(!code.contains("{sysnative}"));
        assert!(code.contains(r"ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe')"));
        // Uninstall calls InitializeUninstall before its confirmation: read-only checks there.
        let initialize = routine(code, "function InitializeUninstall");
        assert!(initialize.contains("TrustedInstallTree()"));
        assert!(!initialize.contains("Exec(") && !initialize.contains("BeginMaintenance"));
        // After confirmation, before files are removed; a failure aborts with every file kept.
        let uninstall = routine(code, "procedure CurUninstallStepChanged");
        assert!(uninstall.contains("CurUninstallStep <> usUninstall"));
        assert!(uninstall.contains("'uninstall --quiet'") && uninstall.contains("BeginMaintenance()"));
        assert!(uninstall.contains("Abort;"));
        assert!(routine(code, "function WriterIdle").contains(r"LeaseIdle('Global\mdfan-engine-supervisor')"));
        assert!(routine(code, "function PendingGpu").contains(r"'SOFTWARE\mdfan\NvidiaRecovery', 'PendingV1'"));
        assert!(routine(code, "function PrepareToInstall").contains("PendingGpu()"));
        assert!(routine(code, "function RepairHandBack").contains("PendingGpu()"));
        assert!(uninstall.contains("PendingGpu()"));
    }
}
