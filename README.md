<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/readme-dark.svg">
    <img alt="mdfan" src="assets/logo/readme-light.svg" width="440">
  </picture>
</p>

# mdfan for Windows

mdfan controls motherboard fan headers from temperature curves. A small elevated Rust engine reads sensors, sets fan duty, and owns the tray icon. Open the separate window to see readings and edit settings. Closing the window keeps the engine running.

**Hardware verification before the first release.** Diagnostic temperature, RPM, PWM and mode reads have been compared with HWiNFO. Manual writes, BIOS hand-back and the engine driving fans are **built and unit-tested, not run on hardware**. The board owner’s first control and restoration checks are still pending. [Board evidence](docs/boards/msi-mpg-z790-carbon-wifi.md) · [First review and fixes](docs/review/REVIEW-2026-12-12.md) · [GPT Pro review and fixes](docs/review/GPT-PRO-2026-12-12.md) · [Round-two reviews and fixes](docs/review/REVIEW-R2-2026-12-12.md) · [Deferred items](docs/review/RELEASE-DEFERRED.md)

## Supported hardware

| Component | Support |
|---|---|
| Operating system | Windows 10 or 11, x64 |
| Motherboard | MSI MPG Z790 CARBON WIFI (MS-7D89), Nuvoton NCT6687D. CPU_FAN, PUMP_FAN and six SYS_FAN headers |
| CPU temperature | Intel package temperature via PawnIO. The reference system used an i7-14700KF |
| GPU temperature | Optional NVIDIA device 0 via NVML in the NVIDIA driver. The default configuration uses only the CPU |

Both motherboard firmware identity and chip detection must match. An unknown board, mismatched chip or failure opening the hardware leaves the engine in a failed state with a reason and no fan commands. The board-porting guide lists the exact identification and owner verification steps. [Adding a board](docs/ADDING-A-BOARD.md)

## Install and first run

1. Install the [PawnIO driver](https://pawnio.eu). Setup checks its 64-bit uninstall registry entry. Keep its default Program Files location: before loading `PawnIOLib.dll`, the engine and the recovery CLI check that the DLL and every folder above it can be changed only by administrators, and refuse to start control otherwise. The log says whether the DLL was refused (reinstall PawnIO into its default folder) or its permissions could not be read.
2. Exit Fan Control and disable its logon startup before letting mdfan take the fans. If switching back later, pause or exit mdfan **before** opening Fan Control.
3. Run the release asset `mdfan-setup-<version>.exe` from the account that will use the controller. Approve elevation for that same account: the engine reads configurations and writes its log with a limited desktop token of the same account, so with UAC disabled (an elevated Explorer) or with over-the-shoulder elevation from a standard account it stays on BIOS control and reports that a limited desktop token for the same account is required. Setup requires the protected Program Files\mdfan folder and verifies its permissions before upgrading. A fresh configuration store receives the board defaults. If an existing selection cannot load at startup, headers stay on BIOS control until a valid file is accepted. Setup copies the window, engine and recovery CLI, registers the **mdfan engine** logon task and requests its first start.
4. Open **mdfan** from Start or the tray. Check the engine state and board on Overview. The default assigns CPU_FAN and PUMP_FAN to separate curves on a 20-second CPU average. System headers stay with the BIOS until assigned. The demo screenshot below uses additional assignments and sensors.
5. On Fans, use **Find my fans** to identify connections. Choose profiles, minimum duties and **No tach** where appropriate, review the pending edits, then choose **Apply**. Check the measured RPM and PWM on the running engine. [Window and engine guide](docs/USING-MDFAN.md)

![Overview with example temperatures and fan readings](crates/fanctl/screenshots/overview.png)

## How profiles work

A **profile** combines one input sensor, a temperature-to-duty curve and response settings. Several fans can share it. For example, a curve that requests 40% at 60 °C and 60% at 70 °C targets 50% at 65 °C. Each fan applies its own minimum after the response settings. A controlled pump has a hardware-role minimum of 50%. For sustained rises and falls, step-by-step examples and missing readings, see [How profiles work](docs/PROFILES.md).

| Curves | Fans |
|---|---|
| ![Editing a profile](crates/fanctl/screenshots/curves-dark.png) | ![Assigning headers and speed signals](crates/fanctl/screenshots/fans.png) |

## Upgrade, uninstall and recover

Save pending window edits before upgrading. Run the newer installer, or use **Settings → Updates**. Under Hub management, update through Hub. Setup asks an existing installed engine to stop before replacing its files, then registers and starts the updated engine. Confirm the new engine state on Overview. [Update and configuration details](docs/USING-MDFAN.md)

The engine also hands back its headers on Windows suspend and checks coexistence again after wake. To hand control back for this session, use **Exit** in the engine tray menu. To uninstall, exit the engine, check the log for restoration failures, then remove **mdfan** in Windows Installed apps. Before its confirmation prompt the uninstaller only checks the installation folder; cancelling there changes nothing. After you confirm, it stops the engine and removes the logon task, and it ends without deleting any file, including the recovery tools, unless hand-back and task removal both succeed. Stop and upgrade also check for outstanding per-header recovery records. User configurations are kept.

**Recovery after a forced exit or a failed hand-back.** A killed process can leave headers at their last manual duty. At its next start the engine first hands back every header recorded as outstanding, including headers the current configuration does not assign, and clears each record only after an automatic-mode readback. If a header cannot be confirmed, the engine makes no manual writes, retries every five seconds and shows **Header recovery needed** in the window and the tray; exit it from the tray before running the recovery command. Tray Exit counts as a deliberate stop, so the logon task does not restart the engine while you recover. With the engine stopped and Fan Control closed, the board owner can run the following from an administrator PowerShell in the mdfan installation folder. Check the output for each header and verify automatic mode with `.\fanctl-poc.exe --once`. If restoration fails, reboot and verify BIOS control.

```powershell
.\fanctl-poc.exe release all
```

## Files and guides

Setup includes this README. For its linked guides and screenshots, open the [repository documentation](https://github.com/Kaan88/mdfan#readme).

| Location | Contents |
|---|---|
| `%ProgramFiles%\mdfan` | Required installation folder, including `mdfan.exe`, `mdfan-engine.exe` and `fanctl-poc.exe` |
| `%APPDATA%\mdfan\configs\<name>.toml` | One complete configuration per file |
| `%APPDATA%\mdfan\active.txt` | Selected configuration name |
| `%APPDATA%\mdfan\config.toml` | Original file kept when migrating to `configs\Default.toml` |
| `%APPDATA%\mdfan\window.toml` | Window preferences and placement |
| `%LOCALAPPDATA%\mdfan\engine.log` | Startup, config, control and error log. Rotates to `engine.old.log` at log initialization if over 1 MiB |

- [Using mdfan](docs/USING-MDFAN.md) covers configuration switching, Identify, stall alerts, Sensors and history, Fan Control import, Settings and the engine.
- [Config reference](docs/CONFIG.md) describes all engine TOML fields. [Example TOML](docs/config.example.toml) matches the Z790 Carbon startup default.
- [Contributor instructions](AGENTS.md) cover the crate map and hardware-free checks. Build with `cargo build --release` on Windows with the MSVC toolchain and Windows SDK. Run the built `mdfan.exe --demo` to explore with sample data and in-memory fan edits.
- [Releasing](docs/RELEASING.md) describes building the installer and its two manifests. [Fan Control observations](docs/FANCONTROL-FINDINGS.md) document the historical comparison. [PLAN.md](PLAN.md), [APP-PLAN.md](APP-PLAN.md) and the [mockups](mockups/README.md) are historical design material.

## Licence and attribution

GPL-3.0-or-later. The engine ports algorithms from CoolerControl and the hardware layer ports published LibreHardwareMonitor code. mdfan is an independent project. Contributions must use published sources or external observations and respect the prohibition on decompiling Fan Control or vendor tools. [Licence](LICENSE) · [Third-party notices](NOTICE.md)
