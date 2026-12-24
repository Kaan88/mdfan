//! NVML is loaded only by the GPU child. A native fault in a driver update
//! cannot unwind through Rust. Losing this pipe loses the reading immediately.
use fanctl_hw::{gpu_fan::Fans, gpu_temp::GpuTemp};
use std::io::{self, Read, Write};
use std::process::{Child, ExitCode};
use std::time::{Duration, Instant};

mod transport;
use transport::Link;

// Requests are one byte. Replies echo it, then a status byte and either a
// little-endian u32 (temperature or fan mask) or, for FAILED, a bounded diagnostic.
const TEMP: u8 = 101;
const AUTO: u8 = 102;
const READY: u8 = 103;
const STATUS: usize = 1;
const FAILED: u8 = 1;
// Like success, and an unsolicited READY follows after reinitialization. Only
// for a missing TEMP. Sharing the byte with FAILED keeps the two exclusive.
const RELOADING: u8 = 2;
const SIZE: usize = 192;
type Packet = [u8; SIZE];

fn reply(op: u8, result: Result<u32, String>) -> Packet {
    let mut packet = [0; SIZE];
    packet[0] = op;
    match result {
        Ok(value) => packet[2..6].copy_from_slice(&value.to_le_bytes()),
        Err(text) => {
            packet[STATUS] = FAILED;
            let n = text.floor_char_boundary(SIZE - 2);
            packet[2..2 + n].copy_from_slice(&text.as_bytes()[..n]);
        }
    }
    packet
}

/// A reply that also says whether the worker reloads NVML next.
fn answer(op: u8, result: Result<u32, String>, reload: bool) -> Packet {
    let mut packet = reply(op, result);
    if reload && packet[STATUS] != FAILED {
        packet[STATUS] = RELOADING;
    }
    packet
}

fn reloads(packet: &Packet) -> bool {
    packet[0] == TEMP && packet[STATUS] == RELOADING
}

fn decode(packet: &Packet) -> Result<u32, String> {
    if packet[STATUS] == FAILED {
        return Err(String::from_utf8_lossy(&packet[2..])
            .trim_end_matches('\0')
            .into());
    }
    Ok(u32::from_le_bytes(packet[2..6].try_into().unwrap()))
}

#[derive(Default)]
pub struct Gpu {
    link: Option<Link>,
    retiring: Option<Child>,
    retry: Option<(Instant, Instant)>,
    missing: bool,
    known_card: bool,
    empty_since: Option<Instant>,
    fresh: bool,
    urgent_restore: bool,
    owned: u32,
}

impl Gpu {
    fn failed(&mut self, reason: io::Error) {
        self.fresh = false;
        self.empty_since = None;
        if let Some(link) = self.link.take() {
            self.retiring = Some(link.retire());
        }
        let now = Instant::now();
        let since = self.retry.map_or(now, |(since, _)| since);
        if self.retry.is_none() {
            crate::log::write(&format!(
                "GPU worker lost ({reason}); retrying independently of motherboard control"
            ));
        }
        self.retry = Some((since, now + gpu_retry_gap(now.duration_since(since))));
    }

    fn stopped(&mut self) -> bool {
        if let Some(child) = &mut self.retiring {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                return false;
            }
            self.retiring = None;
        }
        true
    }

    fn connect(&mut self) -> io::Result<bool> {
        if !self.stopped() || self.retry.is_some_and(|(_, next)| Instant::now() < next) {
            return Ok(false);
        }
        if self.link.is_none() {
            self.link = Some(Link::start()?);
        }
        self.link.as_mut().unwrap().ready()
    }

    fn call(&mut self, op: u8) -> Result<u32, String> {
        let Some(link) = &mut self.link else {
            return Err("GPU worker unavailable".into());
        };
        match link.call(op) {
            Err(e) => {
                self.failed(e);
                Err("GPU worker lost; waiting for recovery".into())
            }
            Ok(packet) => decode(&packet),
        }
    }

    pub fn read(&mut self, now: Instant) -> Option<f32> {
        self.fresh = false;
        let value = match self.connect() {
            Ok(true) => {
                let sample = self.call(TEMP).ok().filter(|v| (1..=255).contains(v));
                // A driver replacement can leave a responsive worker permanently
                // returning no temperature. Give it time for an in-process retry
                // and automatic fan hand-back before discarding the whole job.
                // Keep retrying across replacements, but avoid process churn on
                // machines that have never reported an NVIDIA temperature.
                if sample.is_none()
                    && self.link.is_some()
                    && (self.known_card || self.owned != 0)
                    && now.saturating_duration_since(*self.empty_since.get_or_insert(now))
                        >= GPU_RETRY_EARLY
                {
                    self.failed(io::Error::other(
                        "GPU temperature still unavailable after retry",
                    ));
                }
                sample
            }
            Ok(false) => None,
            Err(e) => {
                self.failed(e);
                None
            }
        };
        if value.is_some() {
            self.known_card = true;
            self.empty_since = None;
            self.retry = None;
            self.fresh = true;
            if self.missing {
                crate::log::write("GPU temperature is back");
            }
        } else if !self.missing {
            crate::log::write(
                "GPU temperature missing; dependent fans use the three-second last-good grace",
            );
        }
        self.missing = value.is_none();
        value.map(|v| v as f32)
    }

    pub fn manual(&mut self, duty: u8) -> Result<(), String> {
        if !std::mem::take(&mut self.fresh) || !(1..=100).contains(&duty) {
            return Err("no fresh GPU reading for this command".into());
        }
        // A timeout can occur after the driver has accepted the write.
        self.urgent_restore = true;
        let mask = self.call(duty)?;
        if !(1..=0xffff).contains(&mask) {
            return Err("invalid NVIDIA ownership acknowledgement".into());
        }
        if self.owned != mask {
            crate::log::write(&format!(
                "NVIDIA manual policy confirmed for fan mask {mask:#x}; requested {duty}%"
            ));
        }
        self.owned = mask;
        Ok(())
    }

    pub fn restore(&mut self) -> Result<Option<u32>, String> {
        self.restore_with(Fans::pending)
    }

    fn restore_with(
        &mut self,
        pending: impl FnOnce() -> Result<bool, String>,
    ) -> Result<Option<u32>, String> {
        // A dead worker could have written a fan without sending its reply.
        // Only trust an empty journal once the previous writer is gone.
        if !self.stopped() {
            return Err("waiting for the previous GPU worker to exit".into());
        }
        if self.owned == 0 && !pending()? {
            self.urgent_restore = false;
            return Ok(None);
        }
        // A same-boot journal also proves a GPU was present. A controller
        // restarted during a driver update may never have seen a good sample.
        self.known_card = true;
        // A pending hand-back gets one immediate reconnect, including at
        // shutdown. Repeated driver faults still obey the normal backoff.
        if self.link.is_none() && std::mem::take(&mut self.urgent_restore) {
            self.retry = None;
        }
        if !self
            .connect()
            .inspect_err(|e| self.failed(io::Error::other(e.to_string())))
            .map_err(|e| e.to_string())?
        {
            return Err("waiting for the GPU worker".into());
        }
        self.fresh = false;
        let restored = self.call(AUTO)?;
        if restored != 0 {
            crate::log::write(&format!(
                "NVIDIA automatic policy confirmed for fan mask {:#x}",
                restored
            ));
        }
        self.urgent_restore = false;
        self.owned = 0;
        Ok((restored != 0).then_some(restored))
    }
}

pub fn worker() -> ExitCode {
    // Keep a driver fault from waiting for an interactive crash dialog.
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    };
    unsafe {
        SetErrorMode(SEM_NOGPFAULTERRORBOX | SEM_FAILCRITICALERRORS);
    }
    if serve().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// A replacement must offer recovery before its first temperature query:
/// that query itself might be the operation crashing the driver. After a failed
/// restore allow readings but defer reinitialization and manual commands.
struct Session {
    restore_first: bool,
    checked: bool,
    sample: Option<u32>,
}

impl Session {
    fn new(pending: bool) -> Self {
        Self {
            restore_first: pending,
            checked: !pending,
            sample: None,
        }
    }

    fn temperature(&mut self, read: impl FnOnce() -> Option<u32>) -> u32 {
        self.sample = if self.restore_first { None } else { read() };
        self.sample.unwrap_or(0)
    }

    fn begin_restore(&mut self) {
        self.sample = None;
        self.restore_first = false;
        self.checked = false;
    }

    fn can_reload(&self, owned: u32) -> bool {
        self.checked && owned == 0 && self.sample.is_none()
    }

    fn allow_manual(&mut self) -> bool {
        matches!(self.sample.take(), Some(1..=110)) && self.checked
    }
}

fn serve() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    transport::verify_lease(&mut input)?;
    let mut source = Source::new();
    let mut fans = Fans::default();
    let mut processes = crate::procs::ProcessList::default();
    let mut clear = || processes.is_running("FanControl.exe") == Some(false);
    let mut session = Session::new(Fans::pending().map_err(io::Error::other)?);
    output.write_all(&reply(READY, Ok(0)))?;
    output.flush()?;
    let mut op = [0];
    while input.read_exact(&mut op).is_ok() {
        let result = match op[0] {
            TEMP => Ok(session.temperature(|| source.nvml.core_temperature())),
            AUTO => {
                session.begin_restore();
                let mask = fans.owned_mask();
                if mask != 0 {
                    fans.apply(&source.nvml, None).map(|()| {
                        session.checked = true;
                        mask
                    })
                } else {
                    Fans::recover(&source.nvml, &mut clear).map(|recovered| {
                        session.checked = true;
                        recovered.unwrap_or(0)
                    })
                }
            }
            duty @ 1..=100 => (|| {
                if !session.allow_manual() || !clear() {
                    fans.apply(&source.nvml, None)?;
                    return Err("missing GPU reading or cannot exclude Fan Control".into());
                }
                fans.apply(&source.nvml, Some(duty))?;
                Ok(fans.owned_mask())
            })(),
            _ => break,
        };
        // The parent waits for READY only after a success reply.
        let reload = op[0] == TEMP
            && result.is_ok()
            && source.reload_due(Instant::now(), &session, fans.owned_mask());
        output.write_all(&answer(op[0], result, reload))?;
        output.flush()?;
        if reload {
            source.nvml.reinitialize();
            output.write_all(&reply(READY, Ok(0)))?;
            output.flush()?;
        }
    }
    fans.apply(&source.nvml, None).map_err(io::Error::other)
}

/// Retry NVML after missing readings. Every 2 s for the first
/// minute of a failure (at logon the driver may come up any moment), then every 10 s.
struct Source {
    nvml: GpuTemp,
    failing_since: Option<Instant>,
    last_init: Instant,
}

const GPU_RETRY_EARLY: Duration = Duration::from_secs(2);
const GPU_RETRY_LATE: Duration = Duration::from_secs(10);
const GPU_EARLY_PHASE: Duration = Duration::from_secs(60);

/// How long to wait between NVML re-inits, `failing_for` into a failure.
fn gpu_retry_gap(failing_for: Duration) -> Duration {
    if failing_for < GPU_EARLY_PHASE {
        GPU_RETRY_EARLY
    } else {
        GPU_RETRY_LATE
    }
}

impl Source {
    fn new() -> Self {
        Source {
            nvml: GpuTemp::new(),
            failing_since: None,
            last_init: Instant::now(),
        }
    }

    fn reload_due(&mut self, now: Instant, session: &Session, owned: u32) -> bool {
        if session.sample.is_some() {
            self.failing_since = None;
            return false;
        }
        // A failed AUTO needs a replacement worker if the driver stays
        // unavailable. Never block that request behind a library reload.
        if !session.can_reload(owned) {
            return false;
        }
        let since = *self.failing_since.get_or_insert(now);
        if now.duration_since(self.last_init) < gpu_retry_gap(now.duration_since(since)) {
            return false;
        }
        self.last_init = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_reply_keeps_its_whole_text_and_never_reads_as_a_reload() {
        let room = SIZE - 2;
        for (text, shown) in [
            ("lost".to_string(), "lost".to_string()),
            (
                "missing GPU reading or cannot exclude Fan Control".into(),
                "missing GPU reading or cannot exclude Fan Control".into(),
            ),
            ("Lüfter gesperrt °C".into(), "Lüfter gesperrt °C".into()),
            ("x".repeat(room), "x".repeat(room)),
            ("x".repeat(room + 50), "x".repeat(room)),
            // The two bytes of ° would straddle the end of the packet.
            (format!("{}°C", "x".repeat(room - 1)), "x".repeat(room - 1)),
            // A 1 in every position a reload flag could be read from.
            ("\u{1}".repeat(room), "\u{1}".repeat(room)),
        ] {
            for (op, reload) in [(60, false), (AUTO, false), (TEMP, false), (TEMP, true)] {
                let packet = answer(op, Err(text.clone()), reload);
                assert_eq!(packet[0], op);
                assert!(!reloads(&packet), "{text:?}");
                assert_eq!(decode(&packet), Err(shown.clone()));
            }
        }
    }

    #[test]
    fn a_success_reply_keeps_its_value_with_and_without_a_reload() {
        for value in [0, 1, 53, 0x0101_0101, u32::MAX] {
            for reload in [false, true] {
                let packet = answer(TEMP, Ok(value), reload);
                assert_eq!(reloads(&packet), reload);
                assert_eq!(decode(&packet), Ok(value));
            }
            for op in [60, AUTO] {
                let packet = answer(op, Ok(value), false);
                assert!(!reloads(&packet));
                assert_eq!(decode(&packet), Ok(value));
            }
        }
    }

    #[test]
    fn interrupted_control_gets_recovery_before_the_faulting_query_and_requires_a_new_sample() {
        let mut session = Session::new(true);
        assert_eq!(session.temperature(|| panic!("read before restore")), 0);
        session.begin_restore();
        assert_eq!(session.temperature(|| Some(50)), 50);
        assert!(!session.allow_manual(), "unconfirmed hand-back");
        session.begin_restore();
        session.checked = true;
        assert!(!session.allow_manual(), "no sample from before hand-back");
        session.temperature(|| Some(55));
        assert!(session.allow_manual());
        assert!(!session.allow_manual());
    }

    #[test]
    fn reload_requires_a_missing_sample_and_no_unresolved_hand_back() {
        let mut session = Session::new(true);
        assert!(!session.can_reload(0));
        session.begin_restore();
        assert!(!session.can_reload(0));
        session.checked = true;
        assert!(!session.can_reload(3));
        assert!(session.can_reload(0));
        session.temperature(|| Some(45));
        assert!(!session.can_reload(0));
    }

    #[test]
    fn nvml_is_retried_often_at_first_then_every_ten_seconds() {
        assert_eq!(gpu_retry_gap(Duration::ZERO), Duration::from_secs(2));
        assert_eq!(
            gpu_retry_gap(Duration::from_secs(59)),
            Duration::from_secs(2)
        );
        assert_eq!(
            gpu_retry_gap(Duration::from_secs(60)),
            Duration::from_secs(10)
        );
        assert_eq!(
            gpu_retry_gap(Duration::from_secs(3600)),
            Duration::from_secs(10)
        );
    }
}
