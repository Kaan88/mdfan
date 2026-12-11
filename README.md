<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/readme-dark.svg">
    <img alt="mdfan" src="assets/logo/readme-light.svg" width="440">
  </picture>
</p>

# mdfan: a minimal fan controller for Windows

**mdfan is a small, open-source fan controller for Windows, written in Rust.** It was built to replace
[Fan Control](https://github.com/Rem0o/FanControl.Releases) on one machine, at a fraction of the CPU and memory, with
the curve engine ported from [CoolerControl](https://gitlab.com/coolercontrol/coolercontrol) and the hardware access
ported from [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor).

> **Status: unfinished, and not developed further by its author.** It supports exactly one board, the
> **MSI MPG Z790 CARBON WIFI (Nuvoton NCT6687D)**, with an Intel CPU and an NVIDIA GPU. Support for other boards is
> meant to come from forks and pull requests: see [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md). The repository is
> written so that an LLM coding agent can do most of that work: start it at [AGENTS.md](AGENTS.md).
>
> mdfan is unofficial and is not affiliated with Fan Control, CoolerControl, LibreHardwareMonitor or MSI.

| What | State |
|---|---|
| `fanctl-poc` CLI: read temperatures, RPM, PWM and mode | **Works**, verified on the board against HWiNFO |
| `fanctl-poc set` / `release`: manual duty, then hand back to the BIOS | Built and reviewed against LHM; **not yet run on hardware** |
| `fanctl-poc log`: record everything as CSV (for comparing with Fan Control) | Works |
| `fanctl-engine`: sensors, curves, hysteresis, step limits (CoolerControl port) | **Done**, 109 tests; checked line by line against CoolerControl |
| `fanctl` UI (four pages, live values from shared memory, edits the config) | **Done**; runs today with `--demo` data |
| `fanctld`: the background engine that actually drives the fans | **Not written.** Specified in [APP-PLAN.md](APP-PLAN.md) (P2) |

So today mdfan is a diagnostic tool, a tested engine and a UI, not yet a working replacement. The missing piece is
`fanctld`; everything it needs exists.

![The Overview page (demo data)](crates/fanctl/screenshots/overview.png)

| Curves | Channels |
|---|---|
| ![The curve editor with the live temperature and duty markers](crates/fanctl/screenshots/curves-dark.png) | ![Per-header profile and floor](crates/fanctl/screenshots/channels.png) |

## Why

Measured on the board, Fan Control V288 freshly started (Controller group off) against the PoC reading every sensor
once a second:

| | CPU (one core) | Private memory |
|---|---|---|
| Fan Control V288 | 4.2 % | 124 MB |
| `fanctl-poc` (live status) | 0.18 % | 28 MB |
| `fanctl` UI, window open, live values updating each second | 0.07 % | 12 MB |
| `fanctl` UI, minimised | 0.001 % | 12 MB |

The design keeps it that way: the engine has no UI toolkit, no fonts and no per-tick allocation, and the UI only
exists while its window is open. See [APP-PLAN.md](APP-PLAN.md).

## What is in the repository

| Crate | What it is |
|---|---|
| [`crates/fanctl-hw`](crates/fanctl-hw) | PawnIO, Super I/O detection, the NCT6687D register map (read, manual write, restore), the Intel package temperature (MSR) and the NVIDIA core temperature (NVML). **The board-specific part.** |
| [`crates/fanctl-core`](crates/fanctl-core) | The config format (TOML, CoolerControl's field names), its validation, the default profile, and the shared-memory status block between engine and UI |
| [`crates/fanctl-engine`](crates/fanctl-engine) | The engine, ported from CoolerControl: time average, EMA and mix sensors, graph curves, hysteresis and response delay (with separate up and down values, and a change applied only once it held for the whole delay: mdfan changes, see [the findings](docs/FANCONTROL-FINDINGS.md)), step limits, the safety latch, "a missing temperature counts as 100 °C". Pure logic, no hardware |
| [`crates/fanctl`](crates/fanctl) | The UI, on the [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs) toolkit: Overview, Curves, Sensors, Channels |
| [`crates/fanctl-poc`](crates/fanctl-poc) | The diagnostic CLI: status, `--once`, `set`, `release`, `log` |
| [`tools/parity_load.py`](tools/parity_load.py), [`crates/fanctl-engine/examples/replay.rs`](crates/fanctl-engine/examples/replay.rs) | The parity check against Fan Control: scripted load, then a tick-by-tick replay |

Documents:

- [docs/FANCONTROL-FINDINGS.md](docs/FANCONTROL-FINDINGS.md): what we learned about Fan Control from the outside, how
  its settings map to mdfan's, and a bug with a workaround.
- [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md): how to add your board (for people and LLM agents).
- [docs/boards/msi-mpg-z790-carbon-wifi.md](docs/boards/msi-mpg-z790-carbon-wifi.md): the supported board, as the
  template for new ones.
- [mockups/](mockups): still pictures of a proposed redesign of the UI, drawn with the same toolkit
  ([curve editor](mockups/out/mdfan-curves-dark.png), [a missing sensor](mockups/out/mdfan-overview-sensor-missing-light.png)).
  The current UI does not look like this yet.
- [PLAN.md](PLAN.md), [APP-PLAN.md](APP-PLAN.md): the original plans, including the `fanctld` specification.
- [NOTICE.md](NOTICE.md): third-party code and where it came from.

## Building and running

Requirements: Windows 10/11 x64, Rust (edition 2024), and the [PawnIO](https://github.com/namazso/PawnIO) driver
installed. Hardware access needs an **administrator** terminal; building and the UI's demo mode do not.

```
cargo build --release
target\release\fanctl-poc.exe --once                      # one status snapshot (admin)
target\release\fanctl-poc.exe                             # live status, 1 s (admin)
target\release\fanctl-poc.exe set 2 40 --for 15           # header 2 at 40 % for 15 s, then BIOS auto (admin)
target\release\fanctl-poc.exe release all                 # hand stuck headers back to the BIOS (admin)
target\release\fanctl-poc.exe log trace.csv               # CSV of temps, RPM, PWM, mode (admin)
target\release\fanctl.exe --demo                          # the UI with animated sample data
cargo test --workspace
```

`set` and `release` refuse to run while Fan Control is running. Every write path restores the BIOS's automatic control
on exit, Ctrl+C, a panic or the console closing.

## Licence

GPL-3.0-or-later ([LICENSE](LICENSE)), because the engine is a port of CoolerControl (GPL-3.0). The hardware code is a
port of LibreHardwareMonitor (MPL-2.0), and the embedded PawnIO modules are LGPL-2.1: see [NOTICE.md](NOTICE.md).

Fan Control is closed source and its licence forbids decompiling and reverse-engineering it. **Nothing in this
repository comes from Fan Control's code**, and contributions must keep it that way; see
[docs/FANCONTROL-FINDINGS.md](docs/FANCONTROL-FINDINGS.md) for what was used instead.
