# Using mdfan

## Configurations and pending edits

Open **Configurations** at the top of the navigation rail. Each named configuration is a complete set of fan assignments, curves, response settings, derived sensors and a poll interval. Use **New** to copy the saved configuration, then select the copy to work on it. You can rename a configuration, including the active one, and delete an inactive one. Names are case-insensitive Windows filename stems of 1–40 ASCII letters, digits, spaces, hyphens or underscores. Outer whitespace is trimmed and Windows device names are reserved.

![Configuration switcher and saved configurations](../crates/fanctl/screenshots/configurations.png)

Changes on Curves, Sensors and Fans accumulate together. **Apply** validates and saves them to the configuration being edited. **Revert** restores that window’s saved copy. Switching with pending edits offers to apply them to the original file or discard them. The engine tray’s **Configuration** submenu checks the last accepted name. A clean window reloads external edits to the selected file. If the draft is dirty, Apply checks the saved bytes and reports any conflict. A window with pending edits can prevent a tray switch. If the selector changes externally while edits are pending, resolve those edits on the original configuration.

The files are in `%APPDATA%\mdfan\configs\`. The sibling `active.txt` contains the selected name without the extension. On initialization, if the selector is absent and Default is the only named configuration, mdfan uses that file. If another named configuration exists, select a valid configuration to repair the missing selector. If Default is absent too, it copies the old `config.toml` byte for byte, or generates board defaults when there is no legacy file. Only then does it write the selector. Migration keeps the original, including an invalid legacy file.

The engine reads and writes user configuration and logs on limited-token workers. Slow storage leaves the control thread free to handle pause, suspend and stop. If the user token is unavailable at startup, the engine waits on BIOS control. The engine checks the selector and selected file every 500 ms independently of its hardware poll. Accepted edits take effect on a tick. Read, parse and validation failures during operation keep the last accepted configuration in memory. If an existing configuration fails to load at startup, every fan stays on BIOS control. The log and Overview identify the error. Repair or select a valid file to enable control. A valid switch also cancels Identify. An empty file or an incomplete save missing its channel list is refused. Use `channel = []` for an explicitly empty assignment list. For hand editing, save the whole document via atomic replacement and reload it in the window before making further edits. [TOML reference](CONFIG.md)

## Fans and Find my fans

Each row corresponds to a physical header. Assign a profile to enable control, enter a descriptive name and choose a minimum duty the connected fan can sustain. Choose **BIOS control** and Apply to release a previously assigned header. A controlled pump always has at least a 50% floor. Check **No tach** for a connected fan without an RPM signal. It can still follow PWM changes. A missing reading, a measured zero and a header configured with no tach have different meanings. Overview reports unconfirmed ownership when manual or BIOS ownership cannot be verified.

**Identify** requests full duty on one header for about five seconds. The engine must be controlling. It saves the header before its first write and, after the test, returns to the profile or restores BIOS control for a previously unassigned header. Pause cancels the test. Observe the actual fan and speed response.

1. Open **Find my fans** from Fans, or from the Overview prompt when there are BIOS-controlled headers. The guide starts with a copy of your current edits.
2. Start the test for the displayed physical header. The guide can test an unassigned header too. It waits for the engine’s Identify countdown. If the engine stops or the request times out, resume control and retry.
3. Confirm whether you can identify the connected fan. **No** stages BIOS control for that header, even if it previously had a profile. **Yes** lets you name it, select a profile or BIOS control, and correct the speed-signal suggestion. Any positive RPM confirms a speed signal, including a steady pump. An inconclusive reading preserves the current tach setting. The guide keeps existing names and profiles, enforces the pump minimum on assignment and shows the floor in its summary.
4. The suggested profile preserves an existing assignment or follows the CPU, pump or system role. If a system header needs a Case profile and none exists, **Create Case profile** uses the example Case curve on raw CPU package temperature. Check the pump minimum on Fans if you are assigning a previously unconfigured pump.
5. Review the summary and load it into pending edits. Choose **Apply** to save or **Revert** to discard pending edits. Canceling the guide before accepting the summary discards the guide’s draft.

![Find my fans review before applying assignments](../crates/fanctl/screenshots/find-fans-summary.png)

## Stall alerts

A controlled, tach-enabled header gets a 15-second grace period. A zero-RPM sample counts only in confirmed manual mode with sufficient commanded duty both before and after the sample. After that, a commanded duty of at least 30% and valid readings of zero RPM for at least ten seconds raise a tray notification and a log entry. Overview names affected fans, Fans marks the rows **stalled**, and a pump gets a distinct warning. Missing RPM samples interrupt the zero-RPM timer. Five seconds of valid positive speed clear an active alert. Pausing resets monitoring, and the header under Identify is excluded during its test. The alert calls for checking the fan, connection and measured speed. The detector itself makes no corrective duty change.

## Sensors and history

Use Sensors to add, rename or edit a derived sensor. For an average choose the source and seconds. For a mix choose the function and sources. Point a profile at the resulting name on Curves. Renaming a source updates every profile, mix, time average and EMA that uses it. The number on a live sensor comes from the running configuration. [Examples and missing-input behavior](PROFILES.md)

**History** shows up to the last hour of the current engine session, including time when the window was closed. Select temperature and fan **Series**, switch fan measurements between duty and RPM, and choose 5, 15, 30 or 60 minutes. Hover for values. The default shows both raw temperatures and the first fan’s duty over five minutes. The plot and legend share line patterns. High contrast uses the theme text color for every trace. Fan duty here is the sampled chip PWM output. A sensor or RPM read that is unavailable leaves a gap. With polls slower than one second, skipped seconds also leave gaps. The engine keeps reading while paused.

Raw temperatures and physical header readings survive an accepted configuration change. Fan labels update to the accepted names. Changing the derived sensor definitions invalidates earlier custom readings so a line cannot splice two definitions. Restarting the engine starts a new history. The ring is in memory and the engine log contains events rather than a recording of the graph.

![Sensor editor and history graph](../crates/fanctl/screenshots/sensors.png)

## Import from Fan Control

In **Settings → Configuration → Import from Fan Control…**, select a JSON configuration from Fan Control’s `Configurations` folder. Read both **Carried over** and **Not carried**. **Cancel** preserves existing edits. **Use this** stages the converted configuration in place of pending edits. Inspect sensors, curves, assignments, tach settings and floors, then choose **Apply** or **Revert**. To preserve the existing configuration as another preset, copy it in Configurations first.

| In the export | What mdfan does |
|---|---|
| Intel package / first NVIDIA core, time averages, supported temperature mixes | Maps recognized IDs, resolves custom sensor dependencies, imports average/max/min/sum mixes. File, offset, unsupported sources, cycles and dependent curves are reported |
| Graph, linear, flat duty | Converts to points on a percentage curve. Fractional duties round to whole percentages. Flat uses CPU package and rises to 100% at the critical temperature |
| Directional hysteresis, delays, ignore at limits | Imports supported response fields and uses mdfan’s sustained-window behavior |
| Per-control step rates and minimum | Imports whole-point rates with a 1,000 ms poll and reports rounding. May create a profile variant when two controls use different rates |
| Follow/sync | Resolves an enabled percent-duty leader to a shared profile. Followers share the leader’s step limits and take the highest minimum in the chain, rounded up. Unsupported offset or proportional Follow assignments stay on BIOS control |
| Motherboard control assignments | Matches chip identifier and channel index against the detected board. Duplicate controls, unknown chip/header, disabled/manual controls, unusable curves and an assigned pump minimum below 50% after rounding leave the affected header on BIOS control |
| RPM-based, mix-of-curves, Trigger or Auto curves | Unsupported. Temperature mixes are a separate supported sensor feature |
| Start/stop boosts, a maximum below 100%, optional missing-sensor handling | Omitted with review notes where recognized. Check that the fan can start and sustain its imported minimum. Imported channels start with tach enabled |

## Engine, tray and recovery

Only one writer can take the headers across all Windows sessions. The diagnostic write and recovery commands share that machine-wide lease. Stop requests reach the engine across sessions. Setup and uninstall verify the installation tree and block new writers while replacing or removing program files. Before writing a header, the engine records its index under the machine registry key `SOFTWARE\mdfan`. Verified automatic-mode readback clears that header. An outstanding index blocks maintenance even if the engine was killed. The recovery command prints each header’s result.

The **mdfan engine** scheduled task starts `mdfan-engine.exe` elevated at the installing user’s interactive logon. The task allows battery operation and has no execution time limit. The window’s **Start the engine** runs this task. The tray can open the window, switch configurations, pause, resume or exit. A second launch waits up to three seconds for the existing window and reports a failure if it cannot confirm the editor lock or locate the window. Demo and live windows have separate single-instance mutexes.

The engine checks the board identity before opening hardware and verifies chip name and capacity. On the first eligible control tick, assigned fans that need a never-seen GPU reading immediately receive full duty. Other profiles start from their own inputs. During control, a failed reading uses its last good value for up to three seconds. On the next tick after that grace expires, or immediately for a source with no good reading, every assigned fan depending on that source receives full duty. Recovery follows the profile's normal downward response. The default needs no GPU reading. The elevated process restricts DLL dependency lookup to System32 and opens NVML from its full System32 path. A driver without that NVML installation reports an unavailable GPU.

The engine arms its polling timers before taking any header. A timer failure triggers hand-back and a failed exit. During control, the engine saves each header under the same bus lock as its first write. A firmware takeover starts a new save on reacquisition. If a write fails, the engine immediately attempts to restore the header and clears the cached duty. An unconfirmed restore retains the saved state for retry. It tries to restore automatic mode when an assignment is removed, on Pause, Fan Control detection, tray Exit, a handled panic, uninstall and Windows session end. A paused engine retries failed hand-backs at roughly five-second intervals. It checks for `FanControl.exe` every hardware poll and before a manual write. An incomplete process scan also pauses control. Both cases require a successful scan showing Fan Control absent before automatic resume. A manual pause lasts until resumed. Pause mdfan before launching Fan Control to avoid a handover race. On suspend the engine releases its headers. On wake it rebuilds the response and sensor windows and checks for Fan Control before reacquiring. A user pause survives sleep.

**If a fan stays at one duty after exit**, inspect the engine log and use the [owner recovery procedure](../README.md#upgrade-uninstall-and-recover). Forced termination and failed restore operations can leave manual mode active. The window and engine check the security owner and write permissions on status and history mappings. Overview reports unconfirmed ownership when telemetry is stale or missing. A failed write clears the applied-duty display and raises an error. Stall detection uses RPM sampled in manual mode with sufficient duty before and after the sample. Only missing inputs used by assigned profiles raise a failsafe warning.

For a manual installation, put all three release executables together in the administrator-protected `%ProgramFiles%\mdfan` folder. Both setup and task registration check the installation tree for writable files and reparse points. Task registration stages its XML in that verified folder and identifies the principal from the Windows token. From an administrator terminal in that folder, `mdfan-engine install` registers and starts the task, `mdfan-engine stop` requests a graceful stop, and `mdfan-engine uninstall` requests a stop and removes the task. These commands accept `--quiet`. Closing the window only closes the editor.

## Settings and updates

Choose Acrylic (default), Mica or Off in **Appearance**. The window saves appearance and placement separately from fan configurations. **About** shows the version and links to the repository, config folder and logs.

Automatic update checks default to on. A live window checks at startup at most once per 24 hours and also offers **Check now**. An offer is for a newer Windows x64 release with the expected installer filename and repository URL. Apply or revert edits before choosing Install. Windows elevates the protected installed helper. It rechecks the offered release and Hub marker, downloads to a unique protected directory under Program Files, and verifies the positive byte length (at most 128 MiB) and SHA-256 there. A system process removes the staged file and directory after Setup exits. The updater passes `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE`, closes the window after launch, and setup requests an unelevated reopen through Explorer. Check Overview and the engine log after the update.

The `managed\mdfan` marker in Hub’s per-user data directory makes the window display **Updates are managed by Hub** and leave checking and installation to Hub. Setup treats a new engine reporting a write failure as a failed startup. Demo mode disables updates. [Release assets and Hub manifest](RELEASING.md)
