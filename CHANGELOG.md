# Changelog

Each release's section below is published as its GitHub release notes. The release workflow refuses to build a tag whose version has no section here. Changes land under Unreleased first; a release renames that heading to `## <version> - <date>`.

## Unreleased

- Remove the fixed 95 °C CPU and 85 °C GPU cutoffs from **AI tuning**. The hardware throttles itself, and many CPUs normally reach 95 °C under a full render. Stop limits are now optional and off by default.
- Add **AI tuning → Options**: choose the workloads, warm-up, measurement and cooldown times, and optional stop limits. The choices are saved.
- Keep an AI tuning run going when a derived sensor really reads 100 °C, instead of treating it as a missing reading.
- Tell the AI how to read results from a throttling CPU or GPU, and record each measurement's warm-up time in the prompt.
- Check that a repeat AI tuning run uses the previous run's workloads, times and tools before it starts. **Use previous options** sets them. The prompt now includes the cooldown.
- Keep the PC awake while an AI tuning suite runs. The display can still turn off.
- Continue an AI tuning suite through brief gaps in temperature or RPM readings instead of stopping at the first missed one.
- End only the current load when it reaches your stop limit, then cool down and continue the suite.
- Load the GPU properly in the AI tuning **GPU render** and **Combined** phases. The old scene left a fast card mostly idle between frames. **Work** now counts fixed blocks of samples there. The renders were measured with Blender 5.3 on one NVIDIA card; the other AI tuning changes in this section are built and unit-tested, without a full suite on hardware.
- Keep finished AI tuning results until a new suite completes. Cancelling, an error or a repeat without enough successful loads brings them back.
- Reset only the AI tuning options when one of their saved values is invalid, not every window preference.
- Let AI tuning proposals raise duty at 75 °C and above. Those points still cannot be lowered.
- Let AI tuning change a curve when a fan's stop threshold is below its minimum duty and so has no effect.
- Say in the AI tuning window and prompt when no curve point can be lowered or raised, and why.
- Ask before Escape, Back, another page, closing the window or an import stops a running AI tuning suite. It keeps recording while the question is open.
- Show which AI tuning load is running and about how long the suite still takes. The taskbar button flashes when the suite ends while the window is in the background.
- Accept the AI's whole reply in **Preview reply** and find its JSON block. A reply with more than one block is refused.
- Say before an AI tuning run which chosen loads will be skipped because Rust, Blender or a GPU reading is missing.
- Add Quick, Standard and Thorough time presets to the AI tuning options.
- Name the affected fans in each AI tuning proposal. Your fan names stay out of the prompt.
- Rate noise with visible **Quiet**, **Audible** and **Loud** buttons. Choosing a rating again clears it.
- Give each AI tuning stop limit its own switch and show an unset one as "Off (hardware protection only)".
- Repeat − and + in the AI tuning options while they are held.
- Mark the active entry in **Configurations** and explain why **Switch** or **Delete** is unavailable.
- Offer **Pause** in the window while the engine is still starting, also when it waits for headers left by an earlier run after **Resume**. When Overview shows **Header recovery needed**, use **Pause control** in the tray.
- Stop NVIDIA fans surging when the card settles around 75 °C: full speed now holds until it cools to 70 °C. Built and unit-tested, not run on hardware.
- Show NVIDIA fan control errors in full instead of cutting them to their first four letters. Built and unit-tested, not run on hardware.
- Resume control by itself once headers left by an earlier run are confirmed on BIOS control, instead of staying paused after **Resume**. Built and unit-tested, not run on hardware.
- Follow the current temperature at once on NVIDIA fans after sleep, a pause or Fan Control, instead of easing in from the speed before the break. Built and unit-tested, not run on hardware.
- Keep a lasting NVIDIA fan control error on screen instead of flickering, and log it once instead of every other reading. Built and unit-tested, not run on hardware.
- Keep NVIDIA fans at their speed when a configuration is applied, unless it no longer controls them. Built and unit-tested, not run on hardware.
- Stop saying Fan Control is running after it has exited while headers left by an earlier run are still being checked, and check them right away. Built and unit-tested, not run on hardware.

## 0.4.0 - 2026-12-17

- Add **Configurations → AI tuning** with an automated workload suite, one clipboard prompt for Silent, Balanced and Cool, and a side-by-side preview that saves separate configurations for repeat testing.
- Run idle, optimized Rust compilation, CPU rendering, CUDA rendering and combined CPU + CUDA rendering in sequence. Missing tools are skipped. A built-in CPU render is available without Blender.
- Compare measurements against the source configuration in the same window. Replies can only adjust eligible Graph and Linear duty points within validated limits. Switching remains a separate action.
- Verification: the workload launchers completed individual jobs locally. The full sequence used simulated readings. Live thermal cutoffs and a full installed tuning session remain unverified.

## 0.3.1 - 2026-12-17

- Keep motherboard fans running through NVIDIA driver updates. GPU monitoring now recovers independently of motherboard control.
- Restart a crashed controller up to three times independently of Task Scheduler. Elevated child processes require an administrator-protected installation.
- Try motherboard hand-back first on pause, sleep and exit. Report unconfirmed NVIDIA hand-back while paused and block engine maintenance while GPU recovery is pending.
- Wait for a retiring GPU worker before restarting the controller. Setup waits for the supervisor to exit and explains when NVIDIA recovery requires a reboot.
- Set the start duty, spin-up duration and stop threshold for each header in **Fans → Start / Stop**. Existing configurations keep the one-poll startup pulse (#29).
- Apply the startup boost when raising the minimum duty starts a stopped fan while its graph holds steady (#29).
- Keep running fans at the requested duty across curve edits. Clear a stall warning after a successful intentional stop and exclude timed spin-up from stall detection (#29).
- Show the full release changelog in Hub, with a short summary while it loads.

## 0.3.0 - 2026-12-16

### Boards and fans

- Add experimental Gigabyte B650 GAMING X AX V2 support on IT8689E revision 2, AMD Raphael Tctl/Tdie and optional T1, T2 and T5 board temperatures (#25). The owner verified all five headers, BIOS hand-back and recovery after forced termination on the release candidate.
- Keep CPU_OPT and SYS_FAN3_PUMP protected at a minimum of 50% by default. Only select **Case fan only** for a confirmed fan, never a pump (#25).
- Organize fans into named, colored groups. Drag to reorder, share a curve and keep individual minimums and start/stop thresholds (#25).
- Distinguish valid 0 RPM readings from unavailable speed. A 0% command does not guarantee that a fan stops.
- Add experimental, opt-in NVIDIA GPU 0 fan control for direct GPU curves. Zero returns control to the driver for native Fan Stop. The engine records GPU ownership by UUID for same-boot recovery. Manual control, pause/resume and normal exit were verified on hardware; NVIDIA interrupted recovery and sleep/wake still need hardware verification (#26).

### Curves, sensors and import

- Add, duplicate, name and delete curves. Delete buttons show which fans, sensors or curves still depend on an item.
- Choose Graph, Flat, Linear, Trigger with separate delays, Auto with idle/load feedback, Sync with offsets or Mix with multiple inputs. Curve averages round down. Existing Auto configurations keep their original behavior.
- Add Offset and File sensors, subtraction and proportional offsets. Missing or stale required file inputs trigger full duty.
- Import older Fan Control `Main` exports and V288 percentage curves, nested mixes, offsets, AMD and NVIDIA temperature sources, start/stop settings and tray colors. Preserve saved tach settings. Review skipped or unresolved items before applying.

### Window and tray

- Scroll Sensors history and Overview sparklines between readings. Hover tracks samples as they move. Gaps stay visible and Windows reduced motion is respected.
- Pin temperature readings to the notification area with independent colors. Engine warnings take priority over numeric icons (#28).
- Choose immediate, delayed or disabled engine startup at Windows sign-in independently of starting the engine when the window opens. Upgrades preserve the sign-in choice.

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
