//! One private request at a time. Only the I/O thread can block on a pipe.
//! A timed-out connection is retired permanently, including its reply queue.
use fanctl_core::object_security::{Created, create_mutex};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle,
};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::{FAILED, Packet, READY, STATUS, reloads};

const STARTUP: Duration = Duration::from_secs(5);
const BUDGET: Duration = Duration::from_millis(80);

fn writer(name: &str) -> io::Result<OwnedHandle> {
    match create_mutex(name)? {
        Created::Existing(handle) => Ok(handle),
        Created::New(_) => Err(io::Error::other("no hardware writer")),
    }
}

/// The parent duplicates its lease into this process *after* job assignment.
/// A worker stuck inside a driver keeps the lease until Windows terminates it.
pub(super) fn verify_lease(input: &mut impl Read) -> io::Result<()> {
    verify_named(input, fanctl_core::ownership::WRITER_LEASE)
}

fn verify_named(input: &mut impl Read, name: &str) -> io::Result<()> {
    let mut bytes = [0; size_of::<usize>()];
    input.read_exact(&mut bytes)?;
    let candidate = usize::from_le_bytes(bytes) as *mut _;
    let lease = writer(name)?;
    // SAFETY: Windows compares two handles in this process, rejecting invalid
    // values. Never take ownership of an untrusted value from a pipe.
    if candidate == lease.as_raw_handle()
        || unsafe { CompareObjectHandles(lease.as_raw_handle(), candidate) } == 0
    {
        return Err(io::Error::other("wrong hardware writer"));
    }
    // The duplicated handle stays open for this process's lifetime.
    Ok(())
}

fn attach(child: &Child) -> io::Result<OwnedHandle> {
    // SAFETY: private, non-inheritable job with an initialized limits buffer.
    // No request or writer handle reaches the child before assignment succeeds.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(raw, child.as_raw_handle()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }
}

pub(super) struct Link {
    child: Child,
    job: OwnedHandle,
    tx: SyncSender<u8>,
    rx: Receiver<Packet>,
    starting: Option<Instant>,
}

impl Link {
    pub fn start() -> io::Result<Self> {
        // The test harness supplies a synthetic link; it must never start a real worker.
        if cfg!(test) {
            return Err(io::Error::other("no real GPU in tests"));
        }
        let lease = writer(fanctl_core::ownership::WRITER_LEASE)?;
        let mut cmd = crate::supervise::command("--gpu-worker")?;
        cmd.stdin(std::process::Stdio::piped());
        Self::spawn(cmd, &lease)
    }

    fn spawn(mut cmd: Command, lease: &OwnedHandle) -> io::Result<Self> {
        let mut child = cmd.spawn()?;
        let job = attach(&child).inspect_err(|_| {
            let _ = child.kill();
        })?;
        let mut remote = std::ptr::null_mut();
        // SAFETY: the source handle and child are live. The remote handle
        // belongs to that process; Windows closes it on any kind of exit.
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                lease.as_raw_handle(),
                child.as_raw_handle(),
                &mut remote,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let handle = (remote as usize).to_le_bytes();
        let mut input = child.stdin.take().unwrap();
        #[cfg(not(test))]
        let mut output = child.stdout.take().unwrap();
        // The Rust test runner prints its own banner to stdout.
        #[cfg(test)]
        let mut output = child.stderr.take().unwrap();
        let (tx, requests) = mpsc::sync_channel(1);
        let (replies, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("gpu-pipe".into())
            .spawn(move || {
                if input.write_all(&handle).is_err() {
                    return;
                }
                loop {
                    let mut packet = [0; super::SIZE];
                    if output.read_exact(&mut packet).is_err() || replies.send(packet).is_err() {
                        break;
                    }
                    if reloads(&packet) {
                        continue; // the worker will send READY without another request
                    }
                    let Ok(request) = requests.recv() else { break };
                    if input.write_all(&[request]).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            child,
            job,
            tx,
            rx,
            starting: Some(Instant::now()),
        })
    }

    pub fn ready(&mut self) -> io::Result<bool> {
        if let Some(start) = self.starting {
            match self.rx.recv_timeout(BUDGET) {
                Ok(p) if p == super::reply(READY, Ok(0)) => self.starting = None,
                Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() < STARTUP => {
                    return Ok(false);
                }
                _ => return Err(io::Error::other("worker failed to initialize")),
            }
        }
        Ok(true)
    }

    pub fn call(&mut self, op: u8) -> io::Result<Packet> {
        if self.starting.is_some() || self.tx.try_send(op).is_err() {
            return Err(io::Error::other("worker unavailable"));
        }
        let packet = self.rx.recv_timeout(BUDGET).map_err(io::Error::other)?;
        if packet[0] != op || (packet[STATUS] > FAILED && !reloads(&packet)) {
            return Err(io::Error::other("invalid worker response"));
        }
        if reloads(&packet) {
            self.starting = Some(Instant::now());
        }
        Ok(packet)
    }

    pub fn retire(self) -> Child {
        drop(self.job);
        self.child
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{AUTO, Gpu, TEMP, answer, reply};
    use std::process::Stdio;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    const REFUSED: &str = "missing GPU reading or cannot exclude Fan Control";
    /// Bytes that would each say "reloading" if error text were read as a flag.
    const ODD: &str = "\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}";

    #[test]
    fn a_refused_command_arrives_whole_and_leaves_the_link_usable() {
        let mut gpu = Gpu {
            link: Some(fake("refuse")),
            ..Gpu::default()
        };
        let now = Instant::now();
        for _ in 0..2 {
            assert_eq!(gpu.read(now), Some(53.0));
            assert_eq!(gpu.manual(60), Err(REFUSED.into()));
            assert_eq!(gpu.call(AUTO), Err(REFUSED.into()));
            assert_eq!(gpu.read(now), Some(53.0));
            // An error reply to a reading is a missing reading, never a reload.
            assert_eq!(gpu.read(now), None);
            assert!(gpu.link.as_ref().unwrap().starting.is_none());
        }
        exited(&gpu.link.take().unwrap().retire());
    }

    // This is the non-elevated Rust test harness, with a private test mutex,
    // no driver, no real writer lease and no recovery registry access.
    #[test]
    fn fixture() {
        let Ok(mode) = std::env::var("MDFAN_TEST_GPU_CHILD") else {
            return;
        };
        let mut input = io::stdin().lock();
        let mut output = io::stderr().lock();
        verify_named(&mut input, &std::env::var("MDFAN_TEST_MUTEX").unwrap()).unwrap();
        if mode == "no-init" {
            std::thread::park();
        }
        if mode == "cold" {
            std::thread::sleep(Duration::from_millis(300));
        }
        let mut owned = false;
        let mut reloaded = false;
        output.write_all(&reply(READY, Ok(0))).unwrap();
        let mut request = [0];
        let mut sampled = false;
        while input.read_exact(&mut request).is_ok() {
            let op = request[0];
            if mode == "reinit" {
                match op {
                    1..=100 => owned = true,
                    AUTO => owned = false,
                    TEMP if sampled && !reloaded => {
                        output.write_all(&answer(TEMP, Ok(0), !owned)).unwrap();
                        if !owned {
                            std::thread::sleep(Duration::from_millis(300));
                            output.write_all(&reply(READY, Ok(0))).unwrap();
                            reloaded = true;
                        }
                        continue;
                    }
                    _ => (),
                }
            }
            if mode == "refuse" && (op != TEMP || sampled) {
                sampled = false;
                let text = if op == TEMP { ODD } else { REFUSED };
                output
                    .write_all(&answer(op, Err(text.into()), false))
                    .unwrap();
                continue;
            }
            if sampled && op == TEMP {
                match mode.as_str() {
                    "transient" => {
                        sampled = false;
                        output.write_all(&reply(TEMP, Ok(0))).unwrap();
                        continue;
                    }
                    "missing" => {
                        output.write_all(&reply(TEMP, Ok(0))).unwrap();
                        continue;
                    }
                    "crash" => std::process::exit(0xc0000005u32 as i32),
                    "late" => std::thread::sleep(Duration::from_secs(10)),
                    "wrong" => {
                        output.write_all(&reply(AUTO, Ok(3))).unwrap();
                        continue;
                    }
                    _ => (),
                }
            }
            let value = match op {
                TEMP => {
                    sampled = true;
                    if mode == "absent" { 0 } else { 53 }
                }
                AUTO => 3,
                1..=100 if mode == "write-fault" => std::process::exit(17),
                1..=100 => 3,
                _ => panic!("unexpected request"),
            };
            output.write_all(&reply(op, Ok(value))).unwrap();
        }
    }

    fn fake(mode: &str) -> Link {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        // Multiple tests can run the same fixture mode concurrently.
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("Local\\mdfan-fake-gpu-{}-{id}-{mode}", std::process::id());
        let Created::New(lease) = create_mutex(&name).unwrap() else {
            panic!()
        };
        cmd.args(["--exact", "gpu::transport::tests::fixture", "--nocapture"])
            .env("MDFAN_TEST_GPU_CHILD", mode)
            .env("MDFAN_TEST_MUTEX", name)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut link = Link::spawn(cmd, &lease).unwrap();
        if !matches!(mode, "no-init" | "cold") {
            while !link.ready().unwrap() {}
        }
        link
    }

    fn exited(child: &Child) {
        // SAFETY: owned process handle; bounded even if the job policy regresses.
        assert_eq!(
            unsafe { WaitForSingleObject(child.as_raw_handle(), 3000) },
            0
        );
    }

    #[test]
    fn a_crash_hang_or_wrong_reply_invalidates_the_sample_and_retires_the_job() {
        for mode in ["crash", "late", "wrong"] {
            let mut gpu = Gpu {
                link: Some(fake(mode)),
                ..Gpu::default()
            };
            assert_eq!(gpu.read(Instant::now()), Some(53.0));
            let start = Instant::now();
            assert_eq!(gpu.read(start), None);
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!(gpu.manual(60).is_err());
            assert!(gpu.link.is_none());
            exited(gpu.retiring.as_ref().unwrap());
            assert!(gpu.stopped());
            assert_eq!(gpu.read(Instant::now()), None, "backoff");
            gpu.retry = None;
            gpu.link = Some(fake("replacement"));
            assert_eq!(gpu.read(Instant::now()), Some(53.0));
            gpu.manual(60).unwrap();
            assert!(
                gpu.manual(60).is_err(),
                "no second duty from a stale sample"
            );
            assert_eq!(gpu.restore().unwrap(), Some(3));
            exited(&gpu.link.take().unwrap().retire());
        }
    }

    #[test]
    fn responsive_worker_losing_temperature_is_replaced_after_a_grace_period() {
        let mut gpu = Gpu {
            link: Some(fake("missing")),
            ..Gpu::default()
        };
        let now = Instant::now();
        assert_eq!(gpu.read(now), Some(53.0));
        gpu.manual(60).unwrap();
        assert_eq!(gpu.read(now), None);
        assert!(gpu.manual(60).is_err());
        assert_eq!(gpu.read(now + Duration::from_millis(1999)), None);
        assert!(gpu.link.is_some());
        assert_eq!(gpu.read(now + Duration::from_secs(2)), None);
        assert!(
            gpu.link.is_none(),
            "missing replies must retire the stale worker"
        );
        exited(gpu.retiring.as_ref().unwrap());
        assert!(gpu.stopped());
        assert_eq!(gpu.owned, 3);
        assert!(gpu.retry.is_some());

        // A replacement started during the update can also get stuck.
        gpu.retry = None;
        gpu.link = Some(fake("absent"));
        assert_eq!(gpu.restore().unwrap(), Some(3));
        assert_eq!(gpu.read(now + Duration::from_secs(5)), None);
        assert!(gpu.link.is_some());
        assert_eq!(gpu.read(now + Duration::from_secs(7)), None);
        exited(gpu.retiring.as_ref().unwrap());
        assert!(gpu.stopped());
        gpu.retry = None;
        gpu.link = Some(fake("restored"));
        assert_eq!(gpu.read(now + Duration::from_secs(10)), Some(53.0));
        gpu.manual(50).unwrap();
        assert_eq!(gpu.restore().unwrap(), Some(3));
        exited(&gpu.link.take().unwrap().retire());
    }

    #[test]
    fn pending_recovery_retires_a_worker_even_without_a_previous_sample() {
        let mut gpu = Gpu {
            link: Some(fake("absent")),
            ..Gpu::default()
        };
        let now = Instant::now();
        assert_eq!(gpu.read(now), None);
        assert_eq!(gpu.restore_with(|| Ok(true)).unwrap(), Some(3));
        assert_eq!(gpu.read(now), None);
        assert_eq!(gpu.read(now + Duration::from_secs(2)), None);
        assert!(
            gpu.link.is_none(),
            "previously controlled card still unavailable"
        );
        exited(gpu.retiring.as_ref().unwrap());
    }

    #[test]
    fn a_good_sample_resets_the_missing_reply_timer() {
        let mut gpu = Gpu {
            link: Some(fake("transient")),
            ..Gpu::default()
        };
        let now = Instant::now();
        for second in [0, 3, 6] {
            let at = now + Duration::from_secs(second);
            assert_eq!(gpu.read(at), Some(53.0));
            assert_eq!(gpu.read(at + Duration::from_secs(1)), None);
            assert!(gpu.link.is_some());
            assert!(gpu.retry.is_none());
        }
        exited(&gpu.link.take().unwrap().retire());
    }

    #[test]
    fn no_gpu_at_startup_does_not_spawn_new_workers_forever() {
        let mut gpu = Gpu {
            link: Some(fake("absent")),
            ..Gpu::default()
        };
        let now = Instant::now();
        for seconds in [0, 2, 10, 60, 3600] {
            assert_eq!(gpu.read(now + Duration::from_secs(seconds)), None);
            assert!(gpu.link.is_some());
            assert!(gpu.retry.is_none());
        }
        exited(&gpu.link.take().unwrap().retire());
    }

    #[test]
    fn mid_write_exit_keeps_the_previous_claim_until_a_new_worker_confirms_auto() {
        let mut gpu = Gpu {
            link: Some(fake("write-fault")),
            owned: 3,
            ..Gpu::default()
        };
        assert_eq!(gpu.read(Instant::now()), Some(53.0));
        assert!(gpu.manual(60).is_err());
        // restore() reaps a worker that has already exited. Observe the
        // process first, then exercise that path regardless of scheduling.
        exited(gpu.retiring.as_ref().unwrap());
        assert!(gpu.restore().is_err());
        assert!(gpu.retiring.is_none());
        assert_eq!(gpu.owned, 3);
        gpu.retry = None;
        gpu.link = Some(fake("restore"));
        assert_eq!(gpu.restore().unwrap(), Some(3));
        assert_eq!(gpu.owned, 0);
        assert!(gpu.manual(60).is_err());
    }

    #[test]
    fn slow_reinit_keeps_the_link_and_allows_automatic_hand_back_first() {
        let mut gpu = Gpu {
            link: Some(fake("reinit")),
            ..Gpu::default()
        };
        let now = Instant::now();
        assert_eq!(gpu.read(now), Some(53.0));
        gpu.manual(60).unwrap();
        assert_eq!(gpu.read(now), None);
        assert_eq!(gpu.restore().unwrap(), Some(3));
        assert_eq!(gpu.read(now), None);
        assert!(gpu.link.as_ref().unwrap().starting.is_some());
        let deadline = now + Duration::from_secs(3);
        while gpu.read(Instant::now()).is_none() {
            assert!(gpu.link.is_some(), "slow reinit retired the worker");
            assert!(Instant::now() < deadline);
        }
        exited(&gpu.link.take().unwrap().retire());
    }

    #[test]
    fn cold_restore_can_span_several_reply_budgets() {
        let mut gpu = Gpu {
            link: Some(fake("cold")),
            owned: 3,
            ..Gpu::default()
        };
        let deadline = Instant::now() + crate::daemon::SUSPEND_BUDGET;
        while gpu.restore().is_err() {
            assert!(Instant::now() < deadline);
            assert_eq!(gpu.owned, 3);
        }
        assert_eq!(gpu.owned, 0);
        exited(&gpu.link.take().unwrap().retire());
    }

    #[test]
    fn startup_hang_is_bounded_and_closing_the_job_kills_the_helper() {
        let mut link = fake("no-init");
        assert!(!link.ready().unwrap());
        link.starting = Some(Instant::now() - STARTUP);
        assert!(link.ready().is_err());
        exited(&link.retire());
    }
}
