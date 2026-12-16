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
    fn scheduler_seconds_and_off_are_distinct_and_bounded() {
        for value in [SignIn::Off, SignIn::After(0), SignIn::After(73), SignIn::After(MAX_SECONDS)] {
            assert_eq!(SignIn::parse(&value.argument()), Ok(value));
        }
        for bad in ["", "missing", "1.5", "-1", "+5", "3601", "20 --quiet"] {
            assert!(SignIn::parse(bad).is_err());
        }
    }
}
