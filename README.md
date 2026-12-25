<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/readme-dark.svg">
    <img alt="mdfan" src="assets/logo/readme-light.svg" width="440">
  </picture>
</p>

# mdfan for Windows

mdfan sets motherboard fan speeds from temperature curves. A small elevated engine, `mdfan-engine.exe`, starts at logon by default, reads the CPU (and optionally GPU) temperature, drives the fan headers you assign and owns the tray icon. The window, `mdfan.exe`, shows the readings and edits the settings; closing it leaves the engine running. Every header you do not assign stays on the motherboard's own (BIOS) fan control.

> [!WARNING]
> **mdfan is new and hardware verification is incomplete.** On the MSI MPG Z790 CARBON WIFI, its read-only temperature, RPM, PWM and mode readings have been compared with HWiNFO. The board owner also verified engine control, pause/resume and normal exit on the NVIDIA test build. Keep the [recovery steps](#give-the-fans-back-to-the-bios) at hand, watch the fans the first time, and see the [board page](docs/boards/msi-mpg-z790-carbon-wifi.md) for what is verified.

## Supported boards

| Component | Support |
|---|---|
| Motherboard | MSI MPG Z790 CARBON WIFI (MS-7D89) with the Nuvoton NCT6687D: CPU_FAN, PUMP_FAN and SYS_FAN1–6 |
| Motherboard (experimental) | Gigabyte B650 GAMING X AX V2 with IT8689E revision 2: CPU_FAN, SYS_FAN1, SYS_FAN2, SYS_FAN3_PUMP and CPU_OPT |
| CPU temperature | Intel CPU package or AMD Raphael Tctl/Tdie through PawnIO |
| GPU temperature | Optional: NVIDIA device 0 through NVML in the NVIDIA driver. The default configuration uses only the CPU |

The engine checks the motherboard's firmware identity and the detected chip before it opens the hardware. On any unlisted board, a different chip, or when the hardware cannot be opened, it controls nothing and shows the reason. To add a board, see [Adding a board](docs/ADDING-A-BOARD.md).

### Experimental Gigabyte support

[Gigabyte B650 GAMING X AX V2](docs/boards/gigabyte-b650-gaming-x-ax-v2.md)
supports fan control on IT8689E revision 2. The board owner verified all five physical
headers and automatic hand-back on PCB revision 1.0, BIOS F42e. CPU_OPT and SYS_FAN3_PUMP
have a 50% protection floor by default. Only select **Case fan only** for a confirmed fan, never a pump.
After a forced exit, the owner verified that the next engine start restored all five headers to automatic mode before resuming control.

### Experimental NVIDIA fan control

Profiles that read GPU core directly can opt into [NVIDIA fan control](docs/NVIDIA.md).
After an interruption, restart the same engine build on the same boot to recover recorded fans; check the log for automatic policy confirmation.
By default the driver controls GPU fans. A zero request returns the fans to
automatic mode, where the card decides whether to stop. The owner verified manual control, pause/resume and normal exit. Crash recovery and sleep/wake still need hardware verification.

## Requirements

- **Windows 10 or 11, x64.** mdfan is developed and tested on Windows 11. On Windows 10 (and Windows 11 before 22H2) the window has no Mica/Acrylic backdrop and draws its chrome in a flat colour instead; Windows 10 itself has not been tested.
- **[PawnIO](https://pawnio.eu)**, the free driver by namazso, in its default Program Files folder. Setup includes the official PawnIO installer and runs it when PawnIO is missing or older. The engine will not load a `PawnIOLib.dll` that non-administrators can change.
- **An administrator account with UAC on.** Install from the account that will use mdfan and approve the UAC prompt for that same account. The engine reads configurations and writes its log with that account's limited desktop token; with UAC off, or when a standard account is elevated with another account's credentials, it stays on BIOS control and says why.
- **Fan Control closed.** Exit Fan Control and remove it from your startup programs. mdfan stays paused while `FanControl.exe` runs.

## Install

Download `mdfan-setup-<version>.exe` from [GitHub Releases](https://github.com/Kaan88/mdfan/releases) and run it. If PawnIO is missing, Setup installs it first with PawnIO's own installer, and it updates an older PawnIO the same way. Setup then installs into `Program Files\mdfan` (the only accepted folder), verifies that only administrators can change it, registers the **mdfan engine** logon task and starts the engine. Uninstalling mdfan leaves PawnIO installed, because other programs use it too.

Setup copies the window, the engine and the recovery tool `fanctl-poc.exe`. On a first install the configuration store gets the board's default configuration. To upgrade, run a newer setup or use **Settings → Updates** in the window; save pending edits first. The same card shows the installed PawnIO version and offers a newer official PawnIO release. Details: [Using mdfan](docs/USING-MDFAN.md#settings-and-updates).

## First run

1. Open **mdfan** from Start or the tray icon. On **Overview**, check that the engine is running and the board is recognised.
2. Default uses a 20-second CPU average. CPU_FAN has a 30% minimum. The Pump profile starts with a 60% minimum on MSI PUMP_FAN or Gigabyte SYS_FAN3_PUMP and CPU_OPT. The remaining system headers stay on BIOS control.
3. On **Fans**, use **Find my fans** to learn which header drives which fan. Name the fans, choose a profile, a minimum duty and **No tach** where needed, then choose **Apply**.
4. Check the measured RPM and duty on Overview. A controlled pump never goes below 50%.

![Overview with example temperatures and fan readings (demo data)](crates/fanctl/screenshots/overview.png)

## Give the fans back to the BIOS

- **For a while:** **Pause** on Overview, or **Pause control (fans back to BIOS)** in the tray menu, hands every header back to BIOS control until you resume.
- **For this session:** **Exit (fans back to BIOS)** in the engine's tray menu hands back every header and ends the engine. A window that is already open leaves it stopped. In **Settings → Engine**, **Start at sign-in** can be immediate (default), delayed or off. **Start the engine when this window opens** is independent. You can always choose **Start the engine** on Overview with the task installed. If a header could not be handed back, the engine says so in its log and in the window and still exits; run the recovery command below.
- **Uninstall:** remove **mdfan** in Windows **Installed apps**. After you confirm, the uninstaller stops the engine, checks that every header was handed back and removes the logon task. If it cannot confirm that, it stops and deletes no file, so the recovery tool stays installed. Run the recovery command, then uninstall again. If a hand-back is still unconfirmed (for example because PawnIO was removed), run the mdfan setup once instead: it installs PawnIO and hands the fans back. Then uninstall. Your configurations are kept.

The engine also hands the headers back when Windows suspends, when Fan Control starts and when the session ends.

**During an NVIDIA driver update**, GPU readings can disappear. A separate process handles NVIDIA calls. If it crashes or stops responding, the engine retries it and keeps controlling motherboard fans. Fans that need a lost reading go to full duty after the usual three-second grace. If NVIDIA automatic control is unconfirmed, stop GPU workloads and [follow the recovery steps](docs/NVIDIA.md#interrupted-control).

**After a crash or a forced stop**, a header can stay at its last manual speed. A supervisor tries to restart a crashed controller up to three times in quick succession. Ending the whole process tree also ends that protection. The engine records every header before it first writes to it. At its next start it hands each recorded header back and confirms BIOS control before it controls anything. If it cannot confirm one, the window shows **Header recovery needed** with the header's name, the tray tooltip says "header recovery needed", and the engine makes no manual writes. Then:

1. Exit the engine from its tray icon (**Exit (fans back to BIOS)**). This counts as a deliberate stop, so Task Scheduler does not restart it.
2. Close Fan Control if it is running.
3. Open an administrator terminal in the mdfan folder and run:

   ```powershell
   cd "$env:ProgramFiles\mdfan"
   .\fanctl-poc.exe release all
   ```

   It prints one line per header. Check the result with `.\fanctl-poc.exe --once`: every header should read `auto`.
4. Choose **Start the engine** in the window, or sign out and in again.

If `release all` reports a failure, restart the computer and check that the fans are on BIOS control. More detail: [Engine, tray and recovery](docs/USING-MDFAN.md#engine-tray-and-recovery).

![Overview when a header's hand-back could not be confirmed (demo data)](crates/fanctl/screenshots/overview-recovery.png)

## Curves and sensors

On **Curves**, choose Graph, Flat, Linear, Trigger, Auto, Sync or Mix, or duplicate an existing curve, then assign it on **Fans**. Mix can combine several curves. Fan Control imports support [all five tested mix functions](docs/FANCONTROL-FINDINGS.md#what-the-export-numbers-mean). Auto filters small fluctuations below the load zone and responds to the temperature trend near load. [Manage curves and sensors](docs/USING-MDFAN.md#managing-curves-and-sensors) explains how to remove unused items.

## Tune fans

**Configurations → Tune fans** runs chosen loads, slows one group of fans at a time and records what that does to the temperatures. From this it offers Silent, Balanced and Cool configurations to save. Start with **Fans → Start / Stop → Measure**, which finds how slowly each fan can run. [Tune fans](docs/USING-MDFAN.md#tune-fans) explains the loads, the limits and the results, and [Commands](docs/USING-MDFAN.md#commands-for-scripts-and-ai-agents) the same work from a script or an AI agent. Built and unit-tested, not run on hardware.

## Temperature tray icons

Open **Sensors → Tray icons** to add individual CPU, GPU or custom
temperature readings. Choose a color for each, then **Apply**. The engine
updates the icons while the window is closed. Status warnings take priority over pinned temperatures. See [tray settings](docs/CONFIG.md#temperature-tray-icons).

## Screenshots

All screenshots use demo data, rendered headless by the test suite.

| Curves | Fans |
|---|---|
| ![Editing a profile's curve and response](crates/fanctl/screenshots/curves-dark.png) | ![Assigning headers, minimum duties and speed signals](crates/fanctl/screenshots/fans.png) |
| **Find my fans** | **Sensors and scrolling history** |
| ![Find my fans summary before applying](crates/fanctl/screenshots/find-fans-summary.png) | ![Derived sensors and the history graph](crates/fanctl/screenshots/sensors.png) |
| **Configurations** | **A missing sensor** |
| ![Saved configurations](crates/fanctl/screenshots/configurations-dark.png) | ![GPU reading lost: affected fans at full duty](crates/fanctl/screenshots/overview-sensor-missing.png) |

## Documentation

- [Using mdfan](docs/USING-MDFAN.md): configurations, Tune fans, Find my fans, measuring fans, commands for scripts, stall alerts, sensors and history, Fan Control import, the engine and tray, recovery, settings and updates.
- [How profiles work](docs/PROFILES.md): curves, response settings, and what happens when a sensor disappears.
- [Config reference](docs/CONFIG.md): every TOML field, its default and its limits. The [example TOML](docs/config.example.toml) is the MSI default configuration.
- [Gigabyte B650 GAMING X AX V2](docs/boards/gigabyte-b650-gaming-x-ax-v2.md): header roles and owner verification.
- [MSI MPG Z790 CARBON WIFI](docs/boards/msi-mpg-z790-carbon-wifi.md): headers, registers and the verification record.
- [Adding a board](docs/ADDING-A-BOARD.md), [Releasing](docs/RELEASING.md), [Engine CPU per tick](docs/PERFORMANCE.md).
- Review records: [first review](docs/review/REVIEW-2026-12-12.md), [GPT Pro review](docs/review/GPT-PRO-2026-12-12.md), [round-two to round-four reviews](docs/review/REVIEW-R2-2026-12-12.md) and [items deferred past the first release](docs/review/RELEASE-DEFERRED.md). [Fan Control observations](docs/FANCONTROL-FINDINGS.md) record the earlier comparison.

Setup installs this README too. Its links work on [GitHub](https://github.com/Kaan88/mdfan#readme).

## Files

| Location | Contents |
|---|---|
| `%ProgramFiles%\mdfan` | `mdfan.exe` (window), `mdfan-engine.exe` (engine) and `fanctl-poc.exe` (diagnostics and recovery) |
| `%APPDATA%\mdfan\configs\<name>.toml` | One complete configuration per file |
| `%APPDATA%\mdfan\active.txt` | The selected configuration's name |
| `%APPDATA%\mdfan\config.toml` | An older single configuration, kept after it is copied to `configs\Default.toml` |
| `%APPDATA%\mdfan\window.toml` | Window preferences and placement |
| `%LOCALAPPDATA%\mdfan\engine.log` | Engine log. At startup a log over 1 MiB moves to `engine.old.log` |
| `HKLM\SOFTWARE\mdfan`, value `PendingHeaders` | Headers whose hand-back is not yet confirmed. Upgrade and uninstall check it |

## Building and contributing

Build on Windows with the Rust MSVC toolchain and the Windows SDK: `cargo build --release`. The live engine starts elevated copies of itself and requires an administrator-protected executable and directory tree. Use the installed build for hardware verification. `mdfan.exe --demo` runs the window on sample data with in-memory edits and touches no hardware. Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before opening a pull request; report security problems privately as described in [SECURITY.md](SECURITY.md).

## Licence and attribution

GPL-3.0-or-later. The engine ports algorithms from CoolerControl, and the hardware layer ports published LibreHardwareMonitor code. mdfan is an independent project. Contributions must use published sources or outside observation; decompiling Fan Control or vendor tools is not allowed. [Licence](LICENSE) · [Third-party notices](NOTICE.md)
