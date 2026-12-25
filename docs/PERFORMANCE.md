# Engine CPU per tick

The owner's installed baseline averaged about 10 ms of process CPU per second over 1.8 hours. On the benchmark machine, checking for an absent executable with ToolHelp alone took 13.109 ms. Process population and Windows version affect this cost.

| Steady one-second tick, eight Z790 headers | Before | After |
|---|---:|---:|
| Process enumeration, CPU | 13.109 ms | 0.028 ms |
| Direct ToolHelp snapshots / native process-list queries | 1 / 0 | 0 / 1 |
| Two config polls, CPU | 0.066 ms | 0.059 ms |
| Selector / TOML content reads | 2 / 0 | 0 / 0 |
| Fake daemon, status, history and tooltip, CPU | 0.0008 ms | 0.0006 ms |
| Idle EC / Intel MSR executor calls | 125 / 2 | 125 / 2 |
| ISA wait / release | 1 / 1 | 1 / 1 |
| Header saves / duty writes at steady temperature | 0 / 0 | 0 / 0 |
| PawnIO wrapper heap allocations | 179 | 0 |
| Healthy NVML init / device lookup / temperature query | 0 / 1 / 1 | 0 / 1 / 1 |

Status v3 keeps its binary layout and publishes the sequence and payload with aligned atomic word accesses. The baseline components sum to **13.18 ms CPU/tick**. A combined run of 10,000 optimized ticks with real process and file checks and simulated hardware measured **0.094 ms CPU/tick**, about 0.0094% of one core at 1 Hz. This covers the control logic, local status publication, one history sample and tooltip formatting. Shell calls on tooltip changes, driver CPU, contention, duty changes and error recovery require a live measurement. A working budget for the measured portion on Windows with basic process information is 0.2 ms/tick.

**Fan Control hand-back.** Every control tick queries Windows for a fresh list of process names. The engine reuses the buffer. Older Windows uses the full process-information class (3.891 ms/check when forced on this machine). ToolHelp remains the fallback on query failure. Only a completed enumeration establishes absence. An incomplete scan triggers hand-back. A changing duty adds a fresh process check just before its write and another once the write has the bus. The steady no-change path still needs one query per tick. At the default interval the maximum scheduled detection delay is one second both before and after. At sensor intervals above one second the existing 500 ms config timer also checks while controlling, reducing the previous worst setting from five seconds to 500 ms. Actual completion includes timer dispatch, ISA contention and the existing two 50 ms handshake waits per restored header.

**Hardware and files.** The chip reads one shared mode byte and eight RPM/PWM triples under one lock. The LpcIO runtime port API is scalar. The mode sample catches BIOS takebacks, and each Intel sample still checks TjMax and thermal status. A busy EC can no longer hold the message thread for 25 byte waits of 500 ms each: one snapshot waits at most 250 ms in total, reads the mode byte first and drops the remaining RPM and PWM bytes when that deadline passes, without resetting the busy page register. Writes and hand-back keep the per-byte 500 ms wait. Module handles stay open. Static C names and stack outputs remove 127 name allocations and 52 result allocations. NVML took 9.7 µs elapsed per sample across 120 reads one second apart. Its process CPU was below timer resolution in that run. The selector and TOML now use file ID, last-write time and length from open handles to catch edits and atomic replacements. A limited-token worker polls metadata and reads content on a change. Configuration validation, menu enumeration, log rotation and appends run outside the hardware thread. The published benchmark predates that worker split. Steady ticks produce no log entry.

**Reproduce locally** using the Cargo test harness.

```powershell
cargo test --release -p fanctld perf_ -- --ignored --nocapture --test-threads=1
```

`MDFAN_PERF_N` overrides each test's iteration count. The harness measures process kernel plus user CPU with `GetProcessTimes` and reports elapsed time separately. Fake-board calls calibrate the EC and MSR budgets against in-memory PawnIO exports. Warmup excludes initial takes and writes. Commit `6557122` contains the pre-optimization benchmark.

For the optional read-only NVIDIA measurement, set `$env:MDFAN_NVML_GAP_MS = '1000'` and run `cargo test --release -p fanctld nvml_read_benchmark -- --ignored --nocapture`. For owner verification, compare engine process CPU over the same duration, config, UI/tray state and workload as the installed baseline. Check hand-back under ordinary bus load and record the configured poll interval, Windows build and number of controlled headers.

Identify uses the half-second management timer to update the selected header and tach. Temperature samples, averages and step limits continue at the configured hardware poll interval, including across a same-interval reload. A reload with a different interval keeps the absolute deadline of the next tick, so repeated edits cannot defer sampling or the three-second missing-sensor rule.
