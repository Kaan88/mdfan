//! `fanctl-poc log <file.csv>`: record temperatures and every channel's RPM, PWM and mode on a
//! fixed schedule, read-only, so Fan Control's behaviour can be recorded side by side and later
//! replayed through fanctl's engine. Safe to run while Fan Control runs (shared ISA bus mutex).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fanctl_hw::cpu_temp::CpuTemp;
use fanctl_hw::gpu_temp::GpuTemp;
use fanctl_hw::isa_mutex::IsaBusMutex;
use fanctl_hw::nct6687d::Nct6687D;
use fanctl_hw::pawnio::{self, PawnDll};
use fanctl_hw::superio::{LpcPort, detect_nct6687d};

use crate::{CTRL_C_PRESSED, DETECT_MUTEX_TIMEOUT_MS, SLEEP_SLICE, UPDATE_MUTEX_TIMEOUT_MS};

pub const DEFAULT_INTERVAL_MS: u64 = 1000;
const MIN_INTERVAL_MS: u64 = 250;
const MAX_INTERVAL_MS: u64 = 5000;

#[derive(Debug, PartialEq, Eq)]
pub struct LogRequest {
    pub path: PathBuf,
    pub interval_ms: u64,
}

pub fn parse_log_args(args: &[String]) -> Result<LogRequest, String> {
    let mut path = None;
    let mut interval_ms = DEFAULT_INTERVAL_MS;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--interval-ms" => {
                let value = args.get(i + 1).ok_or("--interval-ms needs a value")?;
                interval_ms = value
                    .parse()
                    .map_err(|_| format!("--interval-ms: \"{value}\" is not a number"))?;
                if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
                    return Err(format!("--interval-ms must be {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS}"));
                }
                i += 2;
            }
            other if path.is_none() && !other.starts_with("--") => {
                path = Some(PathBuf::from(other));
                i += 1;
            }
            other => return Err(format!("unexpected argument for log: {other}")),
        }
    }
    Ok(LogRequest { path: path.ok_or("log needs an output file, e.g. log fc-trace.csv")?, interval_ms })
}

pub fn csv_header() -> String {
    let mut header = String::from("t_ms,unix_ms,fan_control_running,cpu_package_c,gpu_core_c");
    for i in 0..8 {
        header.push_str(&format!(",rpm{i},pwm_raw{i},manual{i}"));
    }
    header
}

fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(String::new, |v| v.to_string())
}

pub fn run_log(dll: &PawnDll, isa_mutex: &IsaBusMutex, request: LogRequest) -> Result<ExitCode, String> {
    let msr_module = dll
        .open_module(pawnio::INTEL_MSR_BIN)
        .map_err(|err| format!("failed to load the IntelMSR module: {err}"))?;
    let (detected, lpc_module) = {
        let _guard = isa_mutex
            .lock(DETECT_MUTEX_TIMEOUT_MS)
            .map_err(|err| format!("cannot acquire the ISA bus mutex: {err}"))?;
        detect_nct6687d(dll).map_err(|err| err.to_string())?
    };
    let nct = Nct6687D::new(
        LpcPort::attach(&lpc_module, detected.register_port, detected.value_port),
        detected.base_address,
    );
    let cpu = CpuTemp::new(&msr_module);
    let gpu = GpuTemp::new();

    let file = File::create(&request.path)
        .map_err(|err| format!("cannot create {}: {err}", request.path.display()))?;
    let mut out = BufWriter::new(file);
    writeln!(out, "{}", csv_header()).map_err(|e| e.to_string())?;

    println!(
        "Logging every {} ms to {} (Ctrl+C stops). Read-only; Fan Control may keep running.",
        request.interval_ms,
        request.path.display()
    );
    let interval = Duration::from_millis(request.interval_ms);
    let started = Instant::now();
    let mut rows: u64 = 0;
    let mut skipped: u64 = 0;
    let mut next = started;
    loop {
        let cpu_c = cpu.package_temperature().ok();
        let gpu_c = gpu.core_temperature();
        // A busy bus (Fan Control holds the same mutex) skips this tick instead of ending the trace.
        let snapshot = match isa_mutex.lock(UPDATE_MUTEX_TIMEOUT_MS) {
            Ok(_guard) => Some(nct.read_snapshot()),
            Err(_) => {
                skipped += 1;
                None
            }
        };
        let unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let fc = crate::control::is_fan_control_running();
        let mut line = format!(
            "{},{unix_ms},{},{},{}",
            started.elapsed().as_millis(),
            u8::from(fc),
            opt(cpu_c),
            opt(gpu_c)
        );
        for i in 0..8 {
            let (rpm, pwm, manual) = snapshot.as_ref().map_or((None, None, None), |snap| {
                (snap.rpm[i], snap.pwm[i], snap.mode_bits.map(|bits| (bits >> i) & 1))
            });
            line.push_str(&format!(",{},{},{}", opt(rpm), opt(pwm), opt(manual)));
        }
        writeln!(out, "{line}").and_then(|()| out.flush()).map_err(|e| e.to_string())?;
        rows += 1;
        if rows.is_multiple_of(10) {
            print!("\r{rows} rows, {:.0} s, {skipped} bus-busy ticks", started.elapsed().as_secs_f64());
            let _ = std::io::stdout().flush();
        }

        // Keep the schedule, but after a stall skip the missed ticks rather than bursting rows.
        next += interval;
        let now = Instant::now();
        while next <= now {
            next += interval;
        }
        while Instant::now() < next {
            if CTRL_C_PRESSED.load(Ordering::Relaxed) {
                println!("\nStopped after {rows} rows ({skipped} with the bus busy).");
                return Ok(ExitCode::SUCCESS);
            }
            std::thread::sleep(SLEEP_SLICE.min(next.saturating_duration_since(Instant::now())));
        }
        if CTRL_C_PRESSED.load(Ordering::Relaxed) {
            println!("\nStopped after {rows} rows ({skipped} with the bus busy).");
            return Ok(ExitCode::SUCCESS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_path_and_interval() {
        assert_eq!(
            parse_log_args(&args(&["trace.csv"])).unwrap(),
            LogRequest { path: "trace.csv".into(), interval_ms: 1000 }
        );
        assert_eq!(parse_log_args(&args(&["t.csv", "--interval-ms", "500"])).unwrap().interval_ms, 500);
        assert!(parse_log_args(&args(&[])).is_err());
        assert!(parse_log_args(&args(&["t.csv", "--interval-ms", "10"])).is_err());
        assert!(parse_log_args(&args(&["a.csv", "b.csv"])).is_err());
    }

    #[test]
    fn header_has_all_channels() {
        let header = csv_header();
        assert_eq!(header.split(',').count(), 5 + 8 * 3);
        assert!(header.ends_with("rpm7,pwm_raw7,manual7"));
    }
}
