//! The task (or elevated launcher) stays alive outside the controller. Only a
//! failed run that actually acquired the writer lease gets a quick retry.
//! The replacement takes the normal startup path, including the maintenance
//! barrier and the durable motherboard and GPU recovery checks.
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

static CHILD: AtomicBool = AtomicBool::new(false);

/// Never resolve an elevated helper through PATH or a user-writable folder.
pub fn command(mode: &str) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    fanctl_hw::protect::verify_protected_file(&exe)
        .map_err(|why| io::Error::other(why.to_string()))?;
    let mut cmd = fanctl_core::child_env::system_command(&exe)?;
    cmd.arg(mode)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(cmd)
}

fn signal(byte: u8) {
    if CHILD.load(Ordering::Relaxed) {
        let mut output = io::stdout().lock();
        let _ = output.write_all(&[byte]).and_then(|()| output.flush());
    }
}

pub fn armed() {
    signal(b'R');
}
pub fn stopping() {
    signal(b'D');
}

pub fn control() -> ExitCode {
    CHILD.store(true, Ordering::Relaxed);
    std::panic::catch_unwind(crate::app::run).unwrap_or(ExitCode::FAILURE)
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    Failed,
    Retry,
}

fn watch(mut cmd: Command) -> io::Result<Outcome> {
    let mut child = cmd.spawn()?;
    let status = child.wait()?;
    let mut markers = [0; 2];
    let stream = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing controller pipe"))?;
    let mut used = 0;
    // The controller has exited and flushed each marker. Never wait for EOF:
    // a program it started could still have a copy of its stdout handle.
    // SAFETY: stream stays open and the two-byte buffer is writable.
    if unsafe {
        PeekNamedPipe(
            stream.as_raw_handle(),
            markers.as_mut_ptr().cast(),
            2,
            &mut used,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        used = 0;
    }
    Ok(match (&markers[..used as usize], status.success()) {
        (b"RD", false) if status.code() == Some(1) => Outcome::Failed,
        (b"RD", _) => Outcome::Done,
        (b"R", _) => Outcome::Retry,
        (_, true) => Outcome::Done,
        _ => Outcome::Failed,
    })
}

fn supervise(
    mut launch: impl FnMut() -> io::Result<Outcome>,
    mut retry: impl FnMut(usize),
) -> io::Result<ExitCode> {
    // Bound crash loops. A stable minute gives the next fault a fresh budget.
    let mut attempts = 0;
    loop {
        let started = std::time::Instant::now();
        match launch()? {
            Outcome::Done => return Ok(ExitCode::SUCCESS),
            Outcome::Failed => return Ok(ExitCode::FAILURE),
            Outcome::Retry => {
                if started.elapsed() >= Duration::from_secs(60) {
                    attempts = 0;
                }
                if attempts >= 3 {
                    return Ok(ExitCode::FAILURE);
                }
                attempts += 1;
                retry(attempts);
            }
        }
    }
}

pub fn run() -> ExitCode {
    let launch = || -> io::Result<_> {
        let mut cmd = command("--control")?;
        // The controller needs the real account's config and log folders.
        cmd.envs(fanctl_core::child_env::Machine::query()?.profile);
        watch(cmd)
    };
    let retry = |attempt| {
        crate::log::init();
        crate::log::write(&format!(
            "Controller exited unexpectedly; restart attempt {attempt}/3"
        ));
        // Allow the killed GPU job to release its copy of the lease.
        std::thread::sleep(Duration::from_millis(250));
    };
    match supervise(launch, retry) {
        Ok(code) => code,
        Err(e) => {
            crate::win::message_box(
                &format!("Cannot supervise mdfan: {e}\nInstall mdfan in a protected folder."),
                true,
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_faults_are_bounded_and_a_deliberate_stop_ends_the_retry_loop() {
        let mut attempts = Vec::new();
        let code = supervise(|| Ok(Outcome::Retry), |attempt| attempts.push(attempt)).unwrap();
        assert_eq!(attempts, [1, 2, 3]);
        assert_eq!(code, ExitCode::FAILURE);
        attempts.clear();
        let mut outcomes = [Outcome::Retry, Outcome::Done].into_iter();
        let code = supervise(
            || Ok(outcomes.next().unwrap()),
            |attempt| attempts.push(attempt),
        )
        .unwrap();
        assert_eq!(attempts, [1]);
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[test]
    fn retry_only_a_controller_that_started_and_exited_unexpectedly() {
        for (signals, code, want) in [
            ("", 1, Outcome::Failed),
            ("R", 0, Outcome::Retry),
            ("R", 1, Outcome::Retry),
            ("R", -1073741819, Outcome::Retry),
            ("RD", 0, Outcome::Done),
            ("RD", 1, Outcome::Failed),
            ("RD", -1073741819, Outcome::Done),
        ] {
            let mut cmd = Command::new(crate::win::system_dir().unwrap().join("cmd.exe"));
            cmd.args([
                "/d",
                "/c",
                &format!("<nul set /p x={signals}&exit /b {code}"),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            assert_eq!(watch(cmd).unwrap(), want, "{signals}/{code}");
        }
    }
}
