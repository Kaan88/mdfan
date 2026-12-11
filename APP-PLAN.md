# fanctl: the app plan

> Historical working plan. Done: `fanctl-core`, `fanctl-engine`, the `fanctl` UI, and **P2 below**: the engine exists as `crates/fanctld` (`mdfan-engine.exe`), built and unit-tested, not yet run on hardware; P3 (the hardware run) is still open. The plan's names are the old ones: the engine is now `mdfan-engine.exe`, the window `mdfan.exe`, and the config lives at `%APPDATA%\mdfan\config.toml`. Paths under `reference/` are local copies of third-party sources that are not committed: see [NOTICE.md](NOTICE.md).

A minimal replacement for Fan Control on this one machine (MSI MPG Z790 CARBON WIFI, NCT6687D, i7-14700KF, RTX 4070 Ti SUPER). It does only what the current Fan Control profile (`balanced.json`) uses.

**The target is the lowest CPU and RAM use within reason.** Measured baseline, Fan Control V288 freshly started with the Controller group off: 4.2% of one core and 124 MB private memory. The PoC that reads everything every second: 0.18% of one core and 28 MB.

## Architecture: two processes

| | `fanctld.exe` (engine) | `fanctl.exe` (UI) |
|---|---|---|
| Runs | always, elevated (scheduled task at logon, highest privileges, like Fan Control today) | only while its window is open; not elevated |
| Does | reads sensors, runs sensors, profiles and functions, sets fans, restores the BIOS on exit | shows live values and edits the config |
| Uses | `fanctl-hw`, `fanctl-core`, windows-sys. **No toolkit, no winit, no fonts.** | the toolkit (`Kaan88/markdown-shared-rs`, `host` feature), `fanctl-core` |
| Talks | writes a status block to shared memory every tick; re-reads the config file when its modification time changes (checked each tick, no watcher thread) | maps the status block read-only; writes the config file atomically (write temp, rename) |

So when the window is closed, only the engine runs. A UI crash or hang can never affect fan control.

The engine owns one hidden message-only window (raw Win32), for:
- the **tray icon** (Shell_NotifyIcon): left click starts `fanctl.exe`; menu: Open, Exit;
- **sleep and resume** (`WM_POWERBROADCAST`, resume): set manual control again;
- **shutdown and log-off** (`WM_QUERYENDSESSION` / `WM_ENDSESSION`): hand every channel back to BIOS auto.

The engine does not use the toolkit's `tray` module, to stay free of winit and the text stack.

## Workspace

```
fanctl-poc/                 (folder name kept)
  Cargo.toml                workspace
  crates/fanctl-hw/         PawnIO, Super I/O detection, NCT6687D read/write/restore, CPU MSR temp, GPU NVML temp (moved from the PoC's src/)
  crates/fanctl-core/       config types (serde + TOML), validation, the balanced default, the status block layout (done; the contract)
  crates/fanctl-engine/     the engine logic ported from CoolerControl; pure, no hardware, fully unit-tested
  crates/fanctld/           the engine binary
  crates/fanctl/            the UI binary
  crates/fanctl-poc/        the PoC CLI kept as a diagnostic tool (status, --once, set, release)
  reference/                LibreHardwareMonitor and CoolerControl sources (not committed, see NOTICE.md)
```

## What is ported from CoolerControl

Source: `reference/coolercontrol-src/coolercontrold/daemon/src` (commit 0d73fb9, **GPL-3.0**, so this app is GPL-3.0; personal use). Port the algorithms and keep the semantics and their tests. Don't port the device model, repositories, async runtime, Rc/RefCell plumbing or the API.

| Need (Fan Control) | CoolerControl source |
|---|---|
| Time Average sensor | `repositories/custom_sensors_repo.rs`, `CustomSensorKind::TimeAverage` (and `ExponentialMovingAvg`, cheap to include) |
| Mix sensor (Average, Max) | same file, `process_mix_*` (Min, Max, Avg, Delta, Sum; WeightedAvg optional) |
| Graph curve | `engine/utils.rs` `normalize_profile`, `interpolate_profile`; `engine/commanders/graph.rs` |
| Hysteresis, response time, step limits | `engine/processors/functions.rs`: `FunctionStandardPreProcessor` (deviance, response delay, only downward), the duty-threshold post-processor (step size min/max, separate decreasing sizes, threshold hopping), the safety latch |
| Missing sensor | CoolerControl treats a missing temperature as 100 °C (`EMERGENCY_MISSING_TEMP`), so fans go up, never down |
| Sync to Back | not needed: one profile assigned to Back, Bottom, Side and Side Middle |

Not ported: overlay and mix profiles, LCD, file sensors, Fan Control's start/stop kick logic (the cause of the 100% bug).

## The config (TOML, `%APPDATA%\fanctl\config.toml`)

The default config is the current `balanced.json`, translated: sensors CPU Avg (time average 20 s), GPU Avg (10 s), CPU+GPU Avg (mix avg) and Case Temp (mix max); graph profiles Radiator, Pump and Case with the same points; channels 0 Radiator, 1 Pump, 2/3/5/6 Case, 4 and 7 left to the BIOS. Floors: radiator 25, pump 58, case fans 30.

## The UI (only what is used today)

One toolkit host window, four sections in a segment bar:
1. **Overview**: CPU, GPU and every custom sensor's value; one row per channel: name, profile, target %, PWM %, RPM (or "no tach"), mode. Engine state: running, not running, error text.
2. **Curves**: one graph per profile, points drawn with `Painter::stroke_path`, dragged with the mouse, the current temperature and duty marked; sensor dropdown; the function's fields (deviance, response delay, step up, step down) as number fields.
3. **Sensors**: the custom sensors with their fields (kind, sources, window or function).
4. **Channels**: per header: profile (or BIOS), floor %, name.

An Apply button writes the config. The engine picks it up within a tick. Idle cost: it redraws only the changed value rectangles once a second (`request_redraw` of rects, not the window), and the process exits when the window closes.

## Phases

- **P0 (done):** after the PoC's phase 2 lands, restructure into the workspace and write `fanctl-core`'s config types plus the default config. That's the contract both parts below build against.
- **P1 (done), two parts built in parallel:**
  - **A:** `fanctl-core` engine: the ports above plus tests (fake clock, fake sensors), and the status block layout.
  - **B:** `fanctl` UI against the config types and the status block, with a `--demo` mode that animates fake data, so it can be built and seen without the engine.
- **P2 (done):** `crates/fanctld`, binary `mdfan-engine.exe`: the tick loop on a hidden window's timer, the shared-memory status block, config reload by modification time, the tray icon (Open, Pause/Resume, Exit), single instance, paused while Fan Control runs, restore on every exit path it controls, `install` / `uninstall` for the elevated logon task ("mdfan engine"), and the NVML retry with backoff. Unit-tested against a fake board; the hardware run is P3.
- **P3 (open):** review, the hardware run, then measure CPU and RAM against Fan Control.

## Rules for contributors
- Automated agents never run anything elevated or anything that writes to hardware; hardware runs are for the board's owner.
- Toolkit: pin every `mdshared-*` crate at `rev = "2ef854e1cec97acbab63d2937487d4c03226003d"`; follow its `docs/PORTING.md` and the AGENTS.md block in it.
- Keep dependencies few. Prefer fixed-size data and no per-tick allocation in the engine.
