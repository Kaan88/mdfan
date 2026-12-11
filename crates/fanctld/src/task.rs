//! The logon task that starts the engine elevated (`mdfan-engine install` / `uninstall`).
//!
//! It is registered from XML, not with plain `schtasks /Create` flags: those leave Task
//! Scheduler's defaults of a 72-hour time limit (the engine would be killed after three days),
//! no start on battery and below-normal priority.

use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::Command;

use fanctl_core::control::TASK_NAME;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The task: at this user's logon, elevated, no time limit, on battery too, normal priority,
/// never a second instance.
pub fn task_xml(user: &str, exe: &str) -> String {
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
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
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
    let output = Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("schtasks could not be started: {error}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if output.status.success() { Ok(text.trim().to_string()) } else { Err(text.trim().to_string()) }
}

/// `DOMAIN\user` of the current user, as Task Scheduler wants it.
fn current_user() -> Result<String, String> {
    let user = std::env::var("USERNAME").map_err(|_| "USERNAME is not set".to_string())?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
        _ => user,
    })
}

/// Registers the task for this exe and starts it. Needs elevation; a running engine is stopped
/// by the caller first, so the one started is this one.
pub fn install() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|error| format!("cannot find this program's path: {error}"))?;
    let xml = task_xml(&current_user()?, &exe.to_string_lossy());
    // A random name, created new: a file or link planted under a guessable name in the temp
    // folder must not become what an elevated schtasks registers.
    let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let file = std::env::temp_dir().join(format!("mdfan-task-{random:016x}.xml"));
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
    schtasks(&["/Run", "/TN", TASK_NAME])?;
    Ok(format!(
        "mdfan now starts at every logon, and it is running now.\n\nTask: \"{TASK_NAME}\"\nProgram: {}\n\nKeep the programs in this folder: the task starts them from here. The task runs elevated, so the safest place is a folder only administrators can change, such as one under Program Files.",
        exe.display()
    ))
}

/// Removes the task. The running engine is stopped first by the caller.
pub fn uninstall() -> Result<String, String> {
    schtasks(&["/Delete", "/TN", TASK_NAME, "/F"])?;
    Ok("mdfan no longer starts at logon. The fans are on BIOS control.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_has_no_time_limit_and_runs_elevated_at_logon() {
        let xml = task_xml("PC\\kaan", "C:\\Tools\\mdfan & co\\mdfan-engine.exe");
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains("<Command>\"C:\\Tools\\mdfan &amp; co\\mdfan-engine.exe\"</Command>"));
        assert_eq!(xml.matches("<UserId>PC\\kaan</UserId>").count(), 2);
    }
}
