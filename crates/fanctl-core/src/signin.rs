//! Only the logon trigger is optional. The task itself must remain runnable on demand.
use std::os::windows::process::CommandExt;

pub const MAX_SECONDS: u16 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    Off,
    After(u16),
}

impl SignIn {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text == "off" {
            return Ok(Self::Off);
        }
        if text.bytes().all(|b| b.is_ascii_digit())
            && let Ok(seconds @ 0..=MAX_SECONDS) = text.parse()
        {
            return Ok(Self::After(seconds));
        }
        Err(format!("Expected off or 0–{MAX_SECONDS} seconds."))
    }

    pub fn argument(self) -> String {
        match self {
            Self::Off => "off".to_string(),
            Self::After(s) => s.to_string(),
        }
    }
}

/// Only an explicit file-not-found means first installation. Do not silently
/// replace a different account's task or reset a delay on a failed query.
pub fn read() -> Result<Option<SignIn>, String> {
    let output = crate::child_env::powershell_command()
        .and_then(|mut cmd| cmd.creation_flags(0x0800_0000)
            .args(["-Command", include_str!("signin.ps1")]).output())
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("Cannot verify the mdfan task for this account.".into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match text.trim() {
        "missing" => Ok(None),
        value => SignIn::parse(value).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_legacy_tasks_migrate_to_off_only_after_owner_and_action_checks() {
        // Exercise the production decoder against objects in memory, never Task Scheduler.
        let script = include_str!("signin.ps1");
        let helpers = script.split_once("$service =").unwrap().0;
        let decoder = script.split_once("$d = $task.Definition").unwrap().1;
        let fixture = r#"$me=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$exe=[IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'),'mdfan','mdfan-engine.exe')
function MockList($obj) { $list = [Collections.Generic.Dictionary[int,object]]::new(); $list.Add(1,$obj); return $list }
$trigger=[pscustomobject]@{Type=9;UserId=$me;Enabled=$true;Delay='PT1M13S'}
$action=[pscustomobject]@{Type=0;Path=$exe;Arguments=''}
$d=[pscustomobject]@{Triggers=(MockList $trigger);Actions=(MockList $action);Principal=[pscustomobject]@{UserId=$me;LogonType=3;RunLevel=1}}
$task=[pscustomobject]@{Enabled=$false;Definition=$d}"#;
        let checks = r#"
Read-Mode
$task.Enabled=$true; Read-Mode
$trigger.Enabled=$false; Read-Mode
$task.Enabled=$false; $action.Path='other.exe'
try { Read-Mode; throw 'unexpected acceptance' } catch {
    if ($_.Exception.Message -notlike 'Unexpected task owner*') { throw }
    'rejected'
}"#;
        let command = format!("{helpers}\n{fixture}\nfunction Read-Mode {{\n{decoder}\n}}\n{checks}");
        let out = crate::child_env::powershell_command().unwrap()
            .args(["-Command", &command]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(),
            ["off", "73", "off", "rejected"]);
    }

    #[test]
    fn scheduler_seconds_and_off_are_distinct_and_bounded() {
        for value in [SignIn::Off, SignIn::After(0), SignIn::After(73), SignIn::After(MAX_SECONDS)] {
            assert_eq!(SignIn::parse(&value.argument()), Ok(value));
        }
        for bad in ["", "missing", "1.5", "-1", "+5", "3601", "20 --quiet"] {
            assert!(SignIn::parse(bad).is_err());
        }
    }
}
