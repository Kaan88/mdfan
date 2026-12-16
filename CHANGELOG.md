# Changelog

Each release's section below is published as its GitHub release notes. The release workflow refuses to build a tag whose version has no section here. Changes land under Unreleased first; a release renames that heading to `## <version> - <date>`.

## Unreleased

## 0.3.0-rc.1 - 2026-12-16

- Add experimental Gigabyte B650 GAMING X AX V2 control on IT8689E revision 2, AMD Raphael Tctl/Tdie and optional board temperature inputs T1, T2 and T5 (#25).
- Verify saved BIOS state on hand-back. The board owner confirmed all five header mappings and individual automatic restoration, plus startup recovery after forced termination (#25).
- Keep CPU_OPT and SYS_FAN3_PUMP at a 50% minimum by default. Find my fans can mark a confirmed fan on a dual-purpose connector as fan-only (#25).
- Drag fans into order and organize them into named, colored groups with a shared profile and individual minimums and start/stop thresholds (#25).
- Import Fan Control AMD Tctl/Tdie and NVAPI device 0 core sources and per-header Start and Stop percentages (#25).

- Show valid zero RPM readings in Overview and Fans instead of treating them as unavailable.

- Scroll Sensors history and Overview sparklines between readings, respecting Windows reduced motion.

- Choose immediate, delayed or disabled engine startup at Windows sign-in in Settings. Upgrades keep the sign-in choice.

- Import Fan Control V288 Sum, Average, Minimum and Subtract curve mixes, preserving the order of nested inputs.
- Filter small temperature fluctuations on idle/load Auto curves with a nonzero deadband below the load zone.

- Read older Fan Control `Main` exports and V288 Auto speed limits, keep saved tach wiring on import, and support independent Trigger delays up and down.

- Add timed Trigger, idle/load Auto, multi-input Mix with Sum and Subtract, proportional Sync and Offset, subtracting sensor mixes and `.sensor` files. Curve averages now round down. Existing Auto profiles keep their original controller.
- Import recognized Fan Control percentage Trigger, Auto, Max mix, Follow offsets and Offset sensors. Report unsupported or unresolved inputs instead of assigning partial mixes.

- Choose Graph, Flat, Linear, Trigger, Auto, Sync or Mix when adding a curve. Add signed Offset and numbered File sensors, with automatic full duty when a required file is missing or stale.
- Recover recorded NVIDIA fans by GPU UUID after a same-boot engine restart and log policy transitions (#26).
- Add opt-in NVIDIA GPU 0 fan control on direct GPU curves. A zero command returns control to the driver for native Fan Stop on supported cards.

- Add, duplicate, name and delete unassigned curves on Curves. Sensors now places Delete next to Add, and blocked deletions name the fans, curves or sensors that still use the selection.

- Pin temperature sensors to the notification area with independent colors using the themed color picker. Import supported Fan Control tray colors. Numeric icons yield to engine status warnings and keep its menu while the editor is closed.

## 0.2.2 - 2026-12-13

- The window now starts the engine when it opens and finds it stopped, as Overview's **Start the engine** button does. Turn this off in Settings → Engine → **Start the engine when this window opens**. Exiting the engine from the tray while the window is open still stops it.
- Settings scrolls when the window is too short to show all of it.
- After an update from Settings, Setup's log is kept as `update-setup.log` in the installation folder, and Setup records whether it could reopen the window. If it could not, the next time you open mdfan, Settings says so once, with the reason.
- Reopening the window after an update asks Explorer for its desktop the way Microsoft's documented sample does, and tries again for a few seconds before giving up. It counts as reopened only once the window is actually open, within 10 seconds.

## 0.2.1 - 2026-12-12

- With the engine stopped, Overview's banner and Fan Headers card follow the hand-back record instead of always reporting header ownership as unconfirmed: when every header is back on BIOS control they say so, and otherwise they name only the headers the record still lists. Previously a window opened after a clean exit warned about a forced stop.

## 0.2.0 - 2026-12-12

### PawnIO

- Setup now installs the PawnIO driver itself when it is missing, using the official PawnIO 2.2.0 installer bundled in the setup (pinned by SHA-256), and upgrades an older PawnIO (2.1.0 or newer). On an upgrade this happens only after the old engine has handed the fans back to the BIOS. Uninstalling mdfan never removes PawnIO.
- The window checks PawnIO's GitHub releases when it opens and every 24 hours while it stays open, and Settings → Updates offers a newer driver. The elevated helper downloads it into a protected folder, checks its Authenticode signature (signer namazso), hands the fans back to the BIOS, installs it, and restarts the engine only if it was running before.
- mdfan's own update check now also repeats every 24 hours while the window stays open.

### Fixes

- Setup repairs a leftover hand-back record instead of refusing to upgrade: it installs PawnIO if needed, runs the recovery tool and continues once every header reads back on BIOS control. Uninstall in that state says to run Setup once first. (#20)
- The engine retries opening the hardware at logon (for example while the PawnIO service is still starting) instead of staying Failed, and hands recorded headers back first once it gets in. A failed CPU temperature detection is retried in the background. (#19)
- A crash while handing the fans back at a deliberate stop is retried once from the hand-back record before the engine exits. (#22)
- The elevated update and PawnIO helpers start Setup, PowerShell, the PawnIO installer and the engine with an environment built from Windows instead of the user's, and Setup's temporary files now live in an admin-only folder. (#21)
- mdfan's machine-wide lock objects are now admin-only, and a name a non-administrator program took first is reported instead of leaving mdfan silently on BIOS control. (#17, partly)
- Apply keeps a configuration another program wrote at the same moment, as `<name>.conflict-<time>.toml`, and says so. (#10)
- The footer says "applied" only once the engine has confirmed the saved configuration, including when switching between configurations with identical settings; Overview marks a saved configuration the engine has not picked up yet. (#11, #12)
- A header you just unassigned shows "BIOS · pending" until the engine lets go of it. (#13)
- The temperature tile no longer shows an unused or briefly missing input as 100 °C. (#14)
- The release script checks a resumed draft's prerelease flag. (#16)

### Dependencies

- libloading 0.9.1, nvml-wrapper 0.13.0, toml 1.2.3, windows 0.101.0, windows-sys 0.101.0, actions/checkout 7.0.1.

## 0.1.0 - 2026-12-12

First release: fan control for the MSI MPG Z790 Carbon WiFi (NCT6687D) through PawnIO, with the window (configurations, Find my fans, stall alerts, sensors and history, Fan Control import), the engine with its tray, the `fanctl-poc` recovery tool, Setup, and standalone and Hub updates.
