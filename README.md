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
| `fanctl-engine`: sensors, curves, hysteresis, step limits (CoolerControl port) | **Done**, 121 tests; checked line by line against CoolerControl |
| `mdfan` window (`crates/fanctl`, `mdfan.exe`): live values from the status block, engine config editing and window settings | **Done**; still runs alone with `--demo` data |
| `fanctld`: the engine process (`mdfan-engine.exe`) that actually drives the fans | **Built and unit-tested**; not yet run against real fans |

So today mdfan is a complete controller that has not yet driven a real fan: the engine and the window are written and
unit-tested, and the first hardware run is still the owner's.

![The Overview page (demo data)](crates/fanctl/screenshots/overview.png)

| Curves | Fans |
|---|---|
| ![The curve editor with the live temperature and duty markers](crates/fanctl/screenshots/curves-dark.png) | ![Per-header profile and floor](crates/fanctl/screenshots/fans.png) |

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
| [`crates/fanctl-core`](crates/fanctl-core) | The config format (TOML, CoolerControl's field names), its validation, the built-in default a new install starts from and an example config, and the shared-memory status block between engine and UI |
| [`crates/fanctl-engine`](crates/fanctl-engine) | The engine, ported from CoolerControl: time average, EMA and mix sensors, graph curves, hysteresis and response delay (with separate up and down values, and a change applied only once it held for the whole delay: mdfan changes, see [the findings](docs/FANCONTROL-FINDINGS.md)), step limits, the safety latch, "a missing temperature counts as 100 °C". Pure logic, no hardware |
| [`crates/fanctl`](crates/fanctl) | The window, `mdfan.exe`, on the [markdown-shared-rs](https://github.com/Kaan88/markdown-shared-rs) toolkit: Overview, Curves, Sensors, Fans, Settings. It maps the status block read-only and sends the engine a few window messages (see `crates/fanctl-core/src/control.rs`) |
| [`crates/fanctld`](crates/fanctld) | The engine process, `mdfan-engine.exe`: reads the CPU/GPU temperatures and the chip, ticks the engine, writes a header only when needed, publishes the status block, reloads the config when it changes, owns the tray icon. `mdfan-engine install` / `uninstall` manage the elevated logon task |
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

## Installing

The installer is the easy way: `installer\dist\mdfan-setup-<version>.exe`, built from `installer/mdfan.iss` with
`tools/build-installer.ps1` (needs [Inno Setup 6](https://jrsoftware.org/isinfo.php)). It installs both programs (and
`fanctl-poc.exe`, for recovery) into Program Files and refuses to install without the
[PawnIO](https://github.com/namazso/PawnIO) driver (it offers the download, <https://pawnio.eu>). On install it stops a
running engine, registers the logon task and starts the engine (`mdfan-engine install --quiet`), then offers to open
mdfan. Uninstalling runs `mdfan-engine uninstall --quiet`: the fans go back to the BIOS and the logon task is removed.
Your config in `%APPDATA%\mdfan` is kept. The logon task is registered for the user who runs the setup: run it from
your own account, not by entering a different administrator's password at the UAC prompt.

**What a new install controls.** The engine and window start from the detected board's built-in
default when there is no config file. The CPU and pump headers follow curves on a 20-second
CPU average, and system headers stay on BIOS control. The default uses only CPU temperature,
so it works without an NVIDIA GPU. Assign other headers on the Fans page and check **No tach**
for any connected fan without a speed signal. Shape the curves on Curves, then click **Apply**
to save `%APPDATA%\mdfan\config.toml`. The engine reloads the file on its next poll.
`docs/config.example.toml` contains the Z790 Carbon default.

Without the installer:

1. `cargo build --release`.
2. Copy `mdfan-engine.exe` and `mdfan.exe` from `target\release` into one folder under Program Files. The task starts
   the engine elevated, so the folder should be one only administrators can change. Keep the two programs together:
   the tray's Open starts `mdfan.exe` from the engine's folder.
3. Run `mdfan-engine install` in an administrator terminal, from that folder. It registers a Task Scheduler task,
   **"mdfan engine"**, that starts the engine elevated at every logon, and starts the engine now.
4. To stop or remove: Exit in the tray's menu hands the fans back to the BIOS for this session; `mdfan-engine
   uninstall` (administrator) also removes the logon task.

Where things live: the config at `%APPDATA%\mdfan\config.toml` (while there is no file, the built-in default —
`Config::generic()`, a safe CPU-only start — is used by the engine and the window alike),
window preferences at `%APPDATA%\mdfan\window.toml`, and the engine log at `%LOCALAPPDATA%\mdfan\engine.log`
(moved to `engine.old.log` once it passes 1 MB). The window's Settings page also checks for updates.

**Fan Control:** mdfan checks for `FanControl.exe` every tick and pauses itself while it runs — every fan is left to
Fan Control, and mdfan takes over again when it exits. So exit Fan Control and remove it from your startup; do not let
both start at logon. There is a small race at the handover: pause or exit mdfan before starting Fan Control. If a
killed engine (Task Manager, "End task" in Task Scheduler) leaves a header stuck in manual mode, `fanctl-poc release
all` (administrator) hands it back to the BIOS; every exit path the engine controls (tray Exit, uninstall, pause, a
panic, the end of the Windows session) gives the fans back by itself.

Honest status: the engine has not yet run against real fans. Taking and giving back headers is unit-tested against a
fake board; the first hardware run is the owner's.

## Moving from Fan Control

Open **Settings → Configuration → Import from Fan Control…** and choose a configuration JSON from Fan Control's
`Configurations` folder. Review the **Carried over** and **Not carried** lists, then click
**Use this** to stage the imported settings. This replaces any pending edits. Review the
profiles, sensors and header assignments, then click **Apply** to save or **Revert** to discard.
**Cancel** closes the import review without changing your edits.

The importer matches control hardware IDs to the selected board's chip and header order. It
carries graph, linear and flat curves, sync assignments, compatible temperature sensors,
hysteresis (including **Ignore hysteresis at limits**), ramp rates and per-header minimums.
The review flags controls from a different chip, unavailable headers and pump assignments below
the board's minimum. Those assignments are skipped and the affected headers stay on BIOS control.
Mix curves, start/stop settings and optional missing-sensor behavior also appear in the review.
mdfan uses its 100 °C failsafe for missing readings.

## Building and running

Requirements: Windows 10/11 x64, Rust (edition 2024), and the [PawnIO](https://github.com/namazso/PawnIO) driver
installed. Hardware access needs **administrator** rights; building and the window's `--demo` mode do not. Embedding
the brand icon in the two exes needs the MSVC resource compiler (`rc.exe`, which the Windows SDK installed alongside
the MSVC Rust toolchain has); without it the build still works, and both programs run without their icon, with a
`cargo:warning` to say so.

```
cargo build --release
target\release\fanctl-poc.exe --once                      # one status snapshot (admin)
target\release\fanctl-poc.exe                             # live status, 1 s (admin)
target\release\fanctl-poc.exe set 2 40 --for 15           # header 2 at 40 % for 15 s, then BIOS auto (admin)
target\release\fanctl-poc.exe release all                 # hand stuck headers back to the BIOS (admin)
target\release\fanctl-poc.exe log trace.csv               # CSV of temps, RPM, PWM, mode (admin)
target\release\mdfan.exe --demo                           # the window with animated sample data, no hardware
cargo test --workspace
```

Running `mdfan-engine.exe` by hand asks for administrator rights (UAC); to set it up properly, see
[Installing](#installing). `set` and `release` refuse to run while Fan Control is running. Every write path restores
the BIOS's automatic control on exit, Ctrl+C, a panic or the console closing; the engine does the same on pause, when
Fan Control starts, and at the end of the Windows session.

## Licence

GPL-3.0-or-later ([LICENSE](LICENSE)), because the engine is a port of CoolerControl (GPL-3.0). The hardware code is a
port of LibreHardwareMonitor (MPL-2.0), and the embedded PawnIO modules are LGPL-2.1: see [NOTICE.md](NOTICE.md).

Fan Control is closed source and its licence forbids decompiling and reverse-engineering it. **Nothing in this
repository comes from Fan Control's code**, and contributions must keep it that way; see
[docs/FANCONTROL-FINDINGS.md](docs/FANCONTROL-FINDINGS.md) for what was used instead.
