//! Hardware-free release microbenchmarks. Run individually with --ignored --nocapture.

use std::time::Instant;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

fn cpu_ns() -> u64 {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: pseudo-handle to this process and four separate writable FILETIMEs.
    assert_ne!(unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user)
    }, 0);
    let ticks = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    (ticks(kernel) + ticks(user)) * 100
}

pub fn measure(label: &str, default_iterations: u32, mut step: impl FnMut()) -> u32 {
    let n = std::env::var("MDFAN_PERF_N").map_or(default_iterations, |s| s.parse().unwrap());
    assert!(n > 0);
    let start = Instant::now();
    let cpu = cpu_ns();
    for _ in 0..n {
        step();
    }
    let per_call = 1_000.0 * f64::from(n);
    println!("{label} ({n} iterations): {:.3} us CPU, {:.3} us elapsed per iteration",
             (cpu_ns() - cpu) as f64 / per_call, start.elapsed().as_nanos() as f64 / per_call);
    n
}

#[test]
#[ignore = "enumerates processes on this machine"]
fn perf_process_scan() {
    // A guaranteed full scan in the usual case, including on a machine running Fan Control.
    measure("absent executable", 1000, || {
        std::hint::black_box(crate::procs::is_running("AbsentTest.exe"));
    });
}

#[test]
#[ignore = "optional read-only NVML measurement"]
fn perf_nvml() {
    let gpu = fanctl_hw::gpu_temp::GpuTemp::new();
    assert!(gpu.core_temperature().is_some(), "device 0 temperature unavailable");
    measure("device 0 core temperature", 10000, || {
        assert!(std::hint::black_box(gpu.core_temperature()).is_some());
    });
}
