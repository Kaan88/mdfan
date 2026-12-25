//! The task (or elevated launcher) stays alive outside the controller. Only a
//! failed run that actually acquired the writer lease gets a quick retry.
//! The replacement takes the normal startup path, including the maintenance
//! barrier and the durable motherboard and GPU recovery checks.
use fanctl_core::object_security::{Found, find_mutex};
use fanctl_core::ownership::{MAINTENANCE_BARRIER, WRITER_LEASE};
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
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
    mut launch: impl FnMut(bool) -> io::Result<Outcome>,
    mut retry: impl FnMut(usize),
) -> io::Result<ExitCode> {
    // Bound crash loops. A stable minute gives the next fault a fresh budget.
    let mut attempts = 0;
    loop {
        let started = std::time::Instant::now();
        match launch(attempts != 0)? {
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

fn exclusive(name: &str) -> io::Result<OwnedHandle> {
    match fanctl_core::object_security::create_mutex(name)? {
        fanctl_core::object_security::Created::New(handle) => Ok(handle),
        fanctl_core::object_security::Created::Existing(_) => {
            Err(io::Error::new(io::ErrorKind::WouldBlock, "engine busy"))
        }
    }
}

const SUPERVISOR: &str = "Global\\mdfan-engine-supervisor";

// Acquire in this order so stop never takes the writer from a restarting controller.
fn idle(supervisor: &str, writer: &str) -> io::Result<(OwnedHandle, OwnedHandle)> {
    Ok((exclusive(supervisor)?, exclusive(writer)?))
}

pub fn acquire_idle() -> io::Result<(OwnedHandle, OwnedHandle)> {
    idle(SUPERVISOR, WRITER_LEASE)
}

fn launch_when_ready(
    maintenance: &str,
    writer: &str,
    restarting: bool,
    launch: impl FnOnce() -> io::Result<Outcome>,
) -> io::Result<Outcome> {
    // An NVML call can keep the dead controller's job and lease alive during
    // a driver reset. Charge a timeout to the bounded retry count.
    let start = std::time::Instant::now();
    loop {
        if find_mutex(maintenance)? == Found::Trusted {
            return Ok(Outcome::Done);
        }
        if !restarting || find_mutex(writer)? != Found::Trusted {
            return launch();
        }
        if start.elapsed() >= Duration::from_secs(5) {
            return Ok(Outcome::Retry);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn run_guarded() -> io::Result<ExitCode> {
    let guard = match exclusive(SUPERVISOR) {
        Ok(guard) => guard,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(ExitCode::SUCCESS),
        Err(e) => return Err(e),
    };
    // Leave this non-inheritable handle to Windows to close at process exit.
    let _until_exit = std::mem::ManuallyDrop::new(guard);
    let launch = |restarting| {
        launch_when_ready(MAINTENANCE_BARRIER, WRITER_LEASE, restarting, || {
            let mut cmd = command("--control")?;
            cmd.envs(fanctl_core::child_env::Machine::query()?.profile);
            watch(cmd)
        })
    };
    supervise(launch, |attempt| {
        crate::log::init();
        crate::log::write(&format!(
            "Controller exited unexpectedly; restart attempt {attempt}/3"
        ));
    })
}

pub fn run() -> ExitCode {
    match run_guarded() {
        Ok(code) => code,
        Err(_) if matches!(find_mutex(MAINTENANCE_BARRIER), Ok(Found::Trusted)) => {
            ExitCode::SUCCESS
        }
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
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    fn name(which: &str) -> String {
        format!("Local\\mdfan-supervise-{}-{which}", std::process::id())
    }

    #[test]
    fn stop_waits_for_the_supervisor_even_between_controllers() {
        let supervisor = name("parent");
        let writer = name("controller");
        let parent = exclusive(&supervisor).unwrap();
        let worker = exclusive(&writer).unwrap();
        assert!(idle(&supervisor, &writer).is_err());
        drop(worker);
        assert_eq!(
            idle(&supervisor, &writer).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(parent);
        let worker = exclusive(&writer).unwrap();
        assert!(idle(&supervisor, &writer).is_err());
        drop(worker);
        let _both = idle(&supervisor, &writer).unwrap();
        assert!(exclusive(&supervisor).is_err());
        assert!(exclusive(&writer).is_err());
    }

    #[test]
    fn maintenance_cancels_a_restart_before_launch() {
        let maintenance = name("barrier");
        let _guard = exclusive(&maintenance).unwrap();
        assert_eq!(
            launch_when_ready(&maintenance, &name("unused"), true, || {
                panic!("launched during maintenance")
            })
            .unwrap(),
            Outcome::Done
        );
    }

    #[test]
    fn slow_gpu_lease_release_does_not_lose_the_restart() {
        let writer = name("retiring");
        let old = exclusive(&writer).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(old);
        });
        let result = launch_when_ready(&name("clear"), &writer, true, || {
            let _lease = exclusive(&writer)?;
            Ok(Outcome::Done)
        });
        release.join().unwrap();
        assert_eq!(result.unwrap(), Outcome::Done);
    }

    #[test]
    fn repeated_faults_are_bounded_and_a_deliberate_stop_ends_the_retry_loop() {
        let mut attempts = Vec::new();
        let code = supervise(|_| Ok(Outcome::Retry), |attempt| attempts.push(attempt)).unwrap();
        assert_eq!(attempts, [1, 2, 3]);
        assert_eq!(code, ExitCode::FAILURE);
        attempts.clear();
        let mut outcomes = [Outcome::Retry, Outcome::Done].into_iter();
        let code = supervise(
            |_| Ok(outcomes.next().unwrap()),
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
            // The engine has no console, not even in its tests: cmd would open a window of its own.
            cmd.creation_flags(CREATE_NO_WINDOW);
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
