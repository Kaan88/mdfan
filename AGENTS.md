# Instructions for coding agents

1. Read [README.md](README.md) for the project and its verification status.
2. Follow the phases in [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md).
3. Use [the Z790 Carbon board page](docs/boards/msi-mpg-z790-carbon-wifi.md) as the board template.
4. Read the historical [APP-PLAN.md](APP-PLAN.md) for work on the window or either engine crate.

## Rules

- Work within the assigned worktree and follow the task's Git scope and commit requirements.
- Never run elevated or launch `mdfan-engine`, its installer, the window against a live engine,
  `fanctl-poc`, or anything that touches PawnIO, Super I/O, MSRs or fan hardware. A read-only
  `reg query` for motherboard identification is allowed. The board owner runs all hardware checks.
- Use plain Cargo commands. Do not set `CARGO_TARGET_DIR`, `--target-dir`, or Cargo's target or
  build directory settings. Do not raise the number of build jobs.
- Keep NCT6687D behavior and existing TOML files compatible. Unknown boards and mismatched chips
  leave control with the BIOS and report the reason.
- Hold `Global\Access_ISABUS.HTP.Method` for every Super I/O access. Save the header's state and arm
  restoration before writing. Restore BIOS control on every exit path. Refuse manual writes while
  Fan Control runs and enforce a 50% minimum for pump headers.
- Never decompile or reverse-engineer Fan Control or vendor tools. Port from published sources
  such as LibreHardwareMonitor (MPL-2.0), CoolerControl (GPL-3.0), hwmon drivers or datasheets.
  Cite upstream files in source comments and list ports in [NOTICE.md](NOTICE.md).
- Describe verification precisely. Use “built and unit-tested, not run on hardware” when the board
  owner has yet to run the change.

## Commands

```text
cargo build --release
cargo test --workspace
cargo clippy --workspace --all-targets
cargo test -p fanctl -- --ignored shots
```

Run the last command when the window's headless screenshots are affected.

## Crate map

| Path | Responsibility |
|---|---|
| `crates/fanctl-core` | Board table and Windows firmware identity in `board.rs`, TOML config, status block and control messages |
| `crates/fanctl-core/src/fancontrol_import.rs` | Pure converter from Fan Control JSON to a board-validated mdfan config and import notes |
| `crates/fanctl-hw` | PawnIO and ISA mutex, `Chip` discovery and driver modules, CPUID-selected CPU temperature readers, NVML GPU temperature |
| `crates/fanctl-engine` | Hardware-free curve, sensor, hysteresis and failsafe logic |
| `crates/fanctld` | Engine process and tray, the `Board` interface, startup validation, restore policy and fake-board tests |
| `crates/fanctl` | Window, status reader, demo and headless screenshots. Follow the pinned toolkit's `docs/PORTING.md` |
| `crates/fanctl-poc` | Board owner's diagnostic and recovery CLI |
| `tools/` and `fanctl-engine/examples/replay.rs` | Parity tooling |

Use one board-table entry for a supported chip on a new board. Store physical names, tach-pin
capabilities and CPU/pump/system roles there. Put chip register details in the chip driver and
CPU-family details in the CPU temperature module.
