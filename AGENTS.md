# Instructions for coding agents

1. Read [README.md](README.md) for the supported board, requirements, first run and recovery.
2. Read the [board page](docs/boards/msi-mpg-z790-carbon-wifi.md) for what has been verified on hardware, and use it as the template for a new board.
3. Follow the phases in [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md) for a board or CPU port.
4. For the design rationale behind the two-process layout, see the historical [application plan](docs/history/APP-PLAN.md). Its names and defaults are out of date.

## Rules

- Use [docs/CONFIG.md](docs/CONFIG.md) for the named configuration format and [docs/PROFILES.md](docs/PROFILES.md) for response behavior. Keep the reference TOML equal to the board-generated Default (a test checks it).
- Work within the assigned worktree and follow the task's Git scope and commit requirements.
- Never run elevated or launch `mdfan-engine`, its installer, the window against a live engine,
  `fanctl-poc`, or anything that touches PawnIO, Super I/O, MSRs or fan hardware. A read-only
  `reg query` for motherboard identification is allowed. `mdfan.exe --demo` and the headless
  screenshot test touch no hardware. The board owner runs all hardware checks.
- Use plain Cargo commands. Do not set `CARGO_TARGET_DIR`, `--target-dir`, or Cargo's target or
  build directory settings. Do not raise the number of build jobs.
- Keep NCT6687D behavior and existing TOML files compatible. Unknown boards and mismatched chips
  leave control with the BIOS and report the reason.
- Hold `Global\Access_ISABUS.HTP.Method` for every Super I/O access. Record the header in
  `PendingHeaders`, save its state and arm restoration before writing. Restore BIOS control on
  every exit path and clear the record only after an automatic-mode readback. Refuse manual
  writes while Fan Control runs and enforce a 50% minimum for pump headers.
- Keep every limit of a hold (`MSG_HOLD`) in the engine, in `crates/fanctld/src/daemon.rs`: only a
  header with a profile, the pump minimum, a lease that runs out, and an end whenever the fans are
  given back, a temperature reading is missing or one reads 100 °C. Any program can post the
  message, so never rely on its sender to end a hold or to stay within limits.
- Keep the engine free of the UI toolkit, winit and fonts, keep dependencies few, and avoid
  per-tick allocation in the engine. Pin every `mdshared-*` crate at the same `rev` in the root
  `Cargo.toml` and in `mockups/Cargo.toml`, and follow the toolkit's `docs/PORTING.md`.
- Never decompile or reverse-engineer Fan Control or vendor tools. Port from published sources
  such as LibreHardwareMonitor (MPL-2.0), CoolerControl (GPL-3.0), hwmon drivers or datasheets.
  Cite upstream files in source comments and list ports in [NOTICE.md](NOTICE.md).
- Describe verification precisely. Use “built and unit-tested, not run on hardware” when the board
  owner has yet to run the change.
- Keep **Tune fans** right when changing curves, sensors, header roles, response behavior, status
  fields, loads or safety limits. Review the generator (`crates/fanctl-core/src/generator.rs`),
  which must return only configurations that are valid for the board, keep pump and fan minimums
  and leave fans it did not measure alone, and the [guide](docs/USING-MDFAN.md#tune-fans). Every
  way out of a run must end its holds and its load.
- The JSON of `fanctl-poc` (`report.rs`) is an interface for scripts. Raise `SCHEMA` when a field
  changes its meaning or goes away.
- Add a line for every user-visible change under `## Unreleased` in [CHANGELOG.md](CHANGELOG.md),
  with the issue number when there is one. Releases publish their section as the release notes.
- Keep docs, screenshots and examples neutral: no personal names, user names, local paths or
  details of a particular PC or fan setup.

## Commands

```text
cargo build --release
cargo test --workspace --no-fail-fast
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p fanctl -- --ignored shots
```

CI runs the test and Clippy commands on Windows. Run the last command when the window's
headless screenshots are affected, and commit only images that changed visibly: time-based
sparklines differ slightly on every run.

## Crate map

| Path | Responsibility |
|---|---|
| `crates/fanctl-core` | Board table and Windows firmware identity in `board.rs`, TOML config, status block and control messages, and the system-built environment for programs started elevated (`child_env.rs`) |
| `crates/fanctl-core/src/configurations.rs` | Validated configuration names, migration, selector, locking and atomic saves shared by window and engine |
| `crates/fanctl-core/src/ownership.rs`, `object_security.rs` | Machine-wide writer lease, maintenance barrier and the `PendingHeaders` hand-back record; the owner and DACL of those named objects and the check for a name another program took first |
| `crates/fanctl-core/src/status.rs`, `history.rs`, `control.rs` | Versioned status v3, history v1 and window messages. Keep layout, reader checks and writer permissions in sync |
| `crates/fanctl-core/src/fancontrol_import.rs` | Pure converter from Fan Control JSON to a board-validated mdfan config and import notes |
| `crates/fanctl-hw` | PawnIO and ISA mutex, the PawnIO DLL permission check (`protect.rs`), `Chip` discovery and driver modules, CPUID-selected CPU temperature readers, NVML GPU temperature |
| `crates/fanctl-engine` | Hardware-free curve, sensor, hysteresis and failsafe logic |
| `crates/fanctld` | Engine process and tray, the `Board` interface, startup hand-back, restore policy, logon task (`task.rs`) and fake-board tests |
| `crates/fanctl` | Window, status reader, updater, demo and headless screenshots (`shots.rs`). Follow the pinned toolkit's `docs/PORTING.md` |
| `crates/fanctl-core/src/hold.rs`, `calibration.rs` | The sender's side of a hold (renewal, one program at a time, reading a refusal from the status) and the fan measurement: the run, fed one status block per engine tick, and its stored results. The window (`app/measure.rs`) and `fanctl-poc calibrate` drive the same run |
| `crates/fanctl-core/src/cooling_map.rs`, `generator.rs` | The measurement under load, fed like the one above, and the pure generator of Silent, Balanced and Cool from stored results. The window (`app/configurations/tune_fans.rs`, which also starts the loads) and `fanctl-poc map` and `presets` drive the same code |
| `crates/fanctl-poc` | Diagnostic and recovery CLI (`--once`, `set`, `release`, `log`), and the commands that touch no hardware and ask the running engine or read files instead, with `--json` for scripts |
| `crates/fanctl-engine/examples/replay.rs` and `tools/parity_load.py` | Offline replay and reference-load tooling |
| `installer/`, `tools/`, `.github/workflows/release.yml` | Inno Setup, version resources, installer and update manifest. See [docs/RELEASING.md](docs/RELEASING.md) |
| `mockups/` | Standalone drawing reference for the window (`crates/fanctl/src/app/ui.rs` ports `mockups/src/ui.rs`); not a workspace member. See [mockups/README.md](mockups/README.md) |

Use one board-table entry for a supported chip on a new board. Store physical names, tach-pin
capabilities and CPU/pump/system roles there. Put chip register details in the chip driver and
CPU-family details in the CPU temperature module.
