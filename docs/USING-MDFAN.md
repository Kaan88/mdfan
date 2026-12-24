# Using mdfan

## Configurations and pending edits

Open **Configurations** at the top of the navigation rail. Each named configuration is a complete set of fan assignments, curves, response settings, derived sensors and a poll interval. Use **New** to copy the saved configuration, then select the copy to work on it. You can rename a configuration, including the active one, and delete an inactive one. The list marks the active configuration, and the page says why **Switch** or **Delete** is unavailable for the selected one. Names are case-insensitive Windows filename stems of 1–40 ASCII letters, digits, spaces, hyphens or underscores. Outer whitespace is trimmed and Windows device names are reserved.

![Configuration switcher and saved configurations](../crates/fanctl/screenshots/configurations.png)

Changes on Curves, Sensors and Fans accumulate together. **Apply** validates and saves them to the configuration being edited. The footer says the changes are applied only once the running engine reports that it loaded this configuration under its name; until then, and while the engine is stopped or controls nothing, it says they are saved on disk, and Overview's fan header card adds **SAVED CONFIG PENDING** to its caption. **Revert** restores that window’s saved copy. Switching with pending edits offers to apply them to the original file or discard them. The engine tray’s **Configuration** submenu checks the last accepted name. A clean window reloads external edits to the selected file. If the draft is dirty, Apply checks the saved bytes and reports any conflict. If another program changes the file after that check, Apply still saves, keeps the other program's version beside it as `<name>.conflict-<date>-<time>.toml` in the `configs` folder, and names that file in the footer. The configuration list and the engine ignore these files. A window with pending edits can prevent a tray switch. If the selector changes externally while edits are pending, resolve those edits on the original configuration.

The files are in `%APPDATA%\mdfan\configs\`. The sibling `active.txt` contains the selected name without the extension. On initialization, if the selector is absent and Default is the only named configuration, mdfan uses that file. If another named configuration exists, select a valid configuration to repair the missing selector. If Default is absent too, it copies the old `config.toml` byte for byte, or generates board defaults when there is no legacy file. Only then does it write the selector. Migration keeps the original, including an invalid legacy file.

The engine reads and writes user configuration and logs on limited-token workers. Slow storage leaves the control thread free to handle pause, suspend and stop. If the user token is unavailable at startup, the engine waits on BIOS control. The engine checks the selector and selected file every 500 ms independently of its hardware poll. A refused selector or file is read again after five seconds even when its metadata is unchanged, and an accepted file is compared again every 30 seconds; identical content is not applied twice. Accepted edits take effect on a tick. A new poll interval never postpones a control tick that is already due: the next tick runs at the earlier of its pending deadline and the last tick plus the new interval, and the half-second timer runs a due tick whose timer message is late. Read, parse and validation failures during operation keep the last accepted configuration in memory. If an existing configuration fails to load at startup, every fan stays on BIOS control: Overview shows **The configuration could not be loaded** with the file name and the first errors, the tray tooltip says "configuration unavailable, BIOS control", and the log has the full text. Repair or select a valid file to enable control.

![Overview when the selected configuration cannot be loaded (demo data)](../crates/fanctl/screenshots/overview-config-unavailable.png)

A valid switch also cancels Identify. An empty file or an incomplete save missing its channel list is refused. Use `channel = []` for an explicitly empty assignment list. For hand editing, save the whole document via atomic replacement and reload it in the window before making further edits. [TOML reference](CONFIG.md)

## AI tuning

> AI tuning is hidden for now, so **Configurations** has no button for it. This section describes how it works when shown.

Open **Configurations → AI tuning** with a saved configuration the engine has confirmed. Choose **Run suite** once and leave the PC otherwise idle. The window starts and stops each workload automatically. It can be minimized. The top line shows which load is running and about how long is left, counting only the loads that will run. Escape, Back, another page, closing the window and using a Fan Control import ask first: **Keep running** is the default, and the suite keeps recording while the question is open. **Cancel suite** stops at once. Switching configurations from the tray also ends the run, and so does signing out or shutting down, without a question. If the window is in the background when the suite finishes or stops with an error, its taskbar button flashes. Use a normally launched window; workloads refuse elevation.

| Phase | What runs |
|---|---|
| Idle | No generated load. Background apps can affect this baseline. |
| Rust build | Repeated optimized object compilation of a fixed generated Rust library, using the stable x64 MSVC rustup toolchain when installed. No project checkout, package downloads or build scripts. |
| CPU render | Blender Cycles on CPU, or a built-in parallel Mandelbrot render with no delay between frames if Blender is absent. |
| GPU render | Blender Cycles on one CUDA device: a textured 1080p scene with frames sized to keep the card busy for about three seconds each. Requires a GPU reading and exactly one NVIDIA device reported by NVML. |
| Combined | The same scene with both CPU and CUDA enabled, in frames of about 15 seconds. Its **Work** count is therefore coarse, most of all in short measurements. This measures rendering under mixed load. |

mdfan looks for Blender 4.2 or newer in its standard Program Files folder and uses a factory scene in background mode. It uses temporary working folders. Before a run, the window names the chosen loads it will skip because Rust, Blender or a GPU reading is missing. It looks again when you open AI tuning or Options, change the workloads or start a run. Some problems, such as several NVIDIA devices, show only once Blender starts. Missing tools and failed workloads appear as skipped. Windows is kept from sleeping while a suite runs; the display can still turn off. With the default options the full sequence takes about 22 minutes: 60 seconds of warm-up and three minutes of measurement per phase, with 30 seconds between phases. **Work** counts completed compilations, CPU frames, or fixed blocks of 16 samples per pixel for GPU render and Combined, during measurement. Compare it only between runs of the same load. **Duty** averages the commands across assigned headers. **P95** is the temperature at or below which 95% of the observed samples fell. The window samples roughly once per second and can miss brief peaks. **Quiet**, **Audible** and **Loud** are optional noise ratings by ear. Choose the same rating again to clear it.

**Options** chooses the suite. The choices are saved for this Windows user and are locked while a suite runs. Hold **−** or **+** to repeat it.

The time presets set only the warm-up, measurement and cooldown. Workloads and stop limits stay as they are. No preset is highlighted when the times match none of them.

| Preset | Warm-up | Measurement | Cooldown | All five phases |
|---|---|---|---|---|
| Quick | 30 s | 1 min 30 s | 15 s | About 11 min |
| Standard | 1 min | 3 min | 30 s | About 22 min |
| Thorough | 2 min | 5 min | 1 min | About 39 min |

Quick suits a first look. Large coolers may not reach a steady temperature in that time, so prefer Standard or Thorough for comparing configurations.

| Option | Default | Range |
|---|---|---|
| Rust build, CPU render, GPU render, Combined | On | At least one stays on. Idle always runs as the baseline. |
| Warm-up | 1 min | 0 to 10 min |
| Measurement | 3 min | 1 to 15 min |
| Cooldown | 30 s | 0 to 5 min |
| CPU stop limit | Off (hardware protection only) | 70 to 105 °C, starting at 95 °C when switched on |
| GPU stop limit | Off (hardware protection only) | 60 to 95 °C, starting at 85 °C when switched on |

A load that reaches a stop limit is marked **Stopped at your limit** and gives no result. The suite then cools down and continues:

- The next load starts once the cooldown is over and the reading is below your limit, or at least 5 °C below it if the previous load was stopped.
- mdfan waits up to 5 minutes for that after the cooldown. It then starts the load if the reading is below the limit at all. Otherwise the remaining loads are marked **Not started: at your limit** and the suite ends.
- Reaching a limit during Idle ends the suite.

No temperature stops a load unless you set a stop limit. Current CPUs and GPUs throttle themselves near their own limits, and many CPUs are designed to reach 95 °C or more under a full render. A component held at its limit does not get hotter while its throughput falls, so compare **Work** as well as temperatures there. Keep the hardware's own protections enabled. Short measurements can finish without a completed frame on slow hardware, which appears as skipped.

The suite requires a CPU reading even when no curve uses it. It starts only with complete readings: CPU, GPU, derived sensors and RPM where a fan reports it. A derived sensor showing 100 °C that its sources do not explain counts as missing, because the engine uses that value for missing data. While a suite runs, samples without complete readings are dropped. It stops if the gap lasts longer than about 3 seconds, or two missed readings at slow poll intervals, or if too few samples remain. A brief NVIDIA fan control or file sensor warning is treated the same way. Stale readings, an engine restart, a configuration change, a stall or any other engine warning stop the suite at once. The benchmark leaves fan control with the running configuration.

**Run again** keeps the finished results until the new suite completes. Cancelling, leaving, an error or a repeat without enough successful loads brings them back with their noise ratings.

1. After idle and at least one load succeed, choose **Copy AI prompt**. If no curve point can be lowered, or none can change at all, the window and the prompt say so and give the reason. Review the text before sharing it with your chosen assistant. It includes the board model, physical and configured header roles, sensor definitions, fan settings, aggregated temperatures, RPM, duty and activity counts. User-defined names are replaced with IDs or physical header labels. No API key or upload is involved.
2. Copy the AI's whole reply and choose **Preview reply**. mdfan finds the JSON block in it and refuses a reply that has none or more than one. Copying only the block works too. The limit is 64 KB. Compare **Silent**, **Balanced** and **Cool** side by side. Each change names the fans it affects by your own names; these names are not part of the prompt. An empty alternative means keep the current settings. Ratings are subjective; the app has no microphone or sound-level data.
3. **Save copy** creates an inactive configuration. Use **Back** twice and **Switch** to test the selected copy. The original remains available for rollback. The proposals can change up to four existing Graph or Linear duty points by at most five percentage points each. Pump and dual-purpose headers, GPU fan curves, inputs to composed curves, zero floors and fans that may stop are excluded. A stop threshold below the header's minimum duty has no effect, so it does not exclude the curve. Points at or above 75 °C can only be raised, and so can a point whose next point is above 75 °C. 0% and 100% points stay fixed. The active configuration, fan assignments, response settings and limits are never edited by the reply.
4. Keep this window open. Run the suite on the copy under similar ambient conditions. It must use the same workloads and times as the previous run; stop limits may differ. If they do not match, choose **Use previous options**. mdfan also says before running if a tool the previous run used is unavailable. **Previous** shows the source measurements. The next prompt includes both runs and the edits, and requires the same successful workloads. Prefer repeatable improvements at similar throughput. If temperatures rise too much or the difference is within ordinary variation, switch back or keep the better measured copy. Saved configurations persist; measurement history is limited to the current window and its last 12 other rounds.

## Fans and Find my fans

On the [Gigabyte B650 GAMING X AX V2](boards/gigabyte-b650-gaming-x-ax-v2.md),
Default assigns both CPU_OPT and SYS_FAN3_PUMP to Pump with a 60% minimum.
Leave pump protection enabled unless you have confirmed a fan is connected.
The optional Board T1, T2 and T5 sensors are chip inputs; their physical locations
have not been established.

Select **Organize** on Fans. Drag a fan name or its grip to reorder the
rows on Fans and Overview. A group moves together. With a grip focused,
the Up and Down arrow keys also move the row.

Choose **New group** for one fan, then choose that group for each additional
member. The suggested name is selected immediately. Type to replace it or edit **Group name** later. A new group gets an unused color.
Click the color dot to customize it. Dragging lifts a card, and the line
shows where it will land. Escape cancels the drag.
Use the group's single profile selector to set the curve for every
member. Choose **Independent** to leave with the current profile.
Select **Done**, then **Apply**. Each fan keeps its own minimum, start/stop
values, RPM and alerts.
An individual assignment in Find my fans unlinks a member if its profile changes.

Each row corresponds to a physical header. Assign a profile to enable control, enter a descriptive name and choose a minimum duty the connected fan can sustain. Choose **BIOS control** and Apply to release a previously assigned header. A controlled pump always has at least a 50% floor. Check **No tach** for a connected fan without an RPM signal. It can still follow PWM changes. A dash means RPM is unavailable. **0 RPM** means the header reported zero; this alone cannot distinguish a stopped fan from an empty connector. **No tach** means speed monitoring is disabled. A 0% command can still leave a fan spinning at its minimum speed. Overview reports unconfirmed ownership when manual or BIOS ownership cannot be verified.

**Identify** requests full duty on one header for about five seconds. The engine must be controlling. It saves the header before its first write and, after the test, returns to the profile or restores BIOS control for a previously unassigned header. Pause cancels the test. Observe the actual fan and speed response.

1. Open **Find my fans** from Fans, or from the Overview prompt when there are BIOS-controlled headers. The guide starts with a copy of your current edits.
2. Start the test for the displayed physical header. The guide can test an unassigned header too. It waits for the engine’s Identify countdown. If the engine stops or the request times out, resume control and retry.
3. Confirm whether you can identify the connected fan. **No** stages BIOS control for that header, even if it previously had a profile. **Yes** lets you name it, select a profile or BIOS control, and correct the speed-signal suggestion. Any positive RPM confirms a speed signal, including a steady pump. An inconclusive reading preserves the current tach setting. The guide keeps existing names and profiles, enforces the pump minimum on assignment and shows the floor in its summary.
4. The suggested profile preserves an existing assignment or follows the CPU, pump or system role. If a system header needs a Case profile and none exists, **Create Case profile** uses the example Case curve on raw CPU package temperature. Check the pump minimum on Fans if you are assigning a previously unconfigured pump.
5. Review the summary and load it into pending edits. Choose **Apply** to save or **Revert** to discard pending edits. Canceling the guide before accepting the summary discards the guide’s draft.

![Find my fans review before applying assignments](../crates/fanctl/screenshots/find-fans-summary.png)

## Starting and stopping fans

In **Fans → Start / Stop**, set each assigned header independently, including fans in a group. Select **Done** and **Apply** to save.

- **Start** sets the lowest duty during spin-up when output rises from zero. Set it to zero to disable the boost.
- **Duration** holds that starting floor for up to 10,000 ms, checked at each poll. Zero keeps the original one-poll behavior. A higher curve request takes effect immediately.
- **Stop** requests zero below the specified duty. The channel minimum and pump protection still apply. Whether the fan stops at 0% depends on the fan and board.

Applying a curve edit while a fan is running does not restart the boost or the stall grace period. An active boost keeps its original deadline. Changing Start or Duration cancels the current boost; the new settings apply on the next start.

If a fan starts and then slows to zero, check the lowest duty at which it keeps spinning. Set Stop high enough to avoid the unreliable range. If it runs steadily there but struggles to start from rest, adjust Start and Duration. Verify sustained RPM after spin-up. A single positive sample can be brief motion. **Measure** finds both duties for you.

## Measuring fans

**Fans → Start / Stop → Measure** finds what each fan does: its top speed, the lowest duty at which it keeps turning and the duty that starts it from rest. The engine must be controlling the fans, and the header needs a profile and a speed signal.

![Measure view with two measured fans and one being measured (demo data)](../crates/fanctl/screenshots/fans-measure.png)

- **Measure** on a row measures that fan. **Measure all** takes every fan that can be measured, one after another. **Stop** ends the run and returns the fan to its curve.
- A run takes about two minutes. It [holds](#holding-a-fan) the fan at full speed, then lowers the duty ten points at a time and notes the settled speed at each. When a duty stops the fan, the run restarts it at full speed, tries the duty five points higher, lets the fan come to rest and raises the duty five points at a time until it turns again.
- A pump is never run below 50%, so it gets no **Starts at**. Neither does a fan that still turns at 0%.
- Keep the PC idle: the fan's curve is off during its run. The engine's rules for a hold apply. It ends the run on Pause, sleep and exit, when a temperature reading is lost and when one reaches 100 °C. The view then shows the engine's reason, and earlier results stay.
- The window keeps measuring while you use other pages and stops when it closes. Overview marks the fan **held**. Identify is unavailable during a run.

Results are stored per board in `calibration.json` in the configuration folder and serve every configuration. Measure a fan again after replacing it or changing its control mode in the BIOS.

Back on Start / Stop, **Use measured** appears when a measurement differs from the fields. It sets Start to the duty that started the fan and Stop to the lowest duty it kept turning at, for each fan with a profile, and leaves Duration alone. These are pending edits: **Apply** saves them.

From a terminal, `fanctl-poc calibrate <index>` or `fanctl-poc calibrate all` runs the same measurement without the window and stores it in the same file. It needs no administrator rights.

## Stall alerts

A controlled, tach-enabled header gets a 15-second grace period. A zero-RPM sample counts only in confirmed manual mode with sufficient commanded duty both before and after the sample. After that, a commanded duty of at least 30% and valid readings of zero RPM for at least ten seconds raise a tray notification and a log entry. Overview names affected fans, Fans marks the rows **stalled**, and a pump gets a distinct warning. Missing RPM samples interrupt the zero-RPM timer. The zero-RPM timer excludes the configured spin-up interval. Five seconds of valid positive speed or a successful zero-duty command clear an active alert. A lower nonzero command by itself does not clear the warning. Pausing resets monitoring, and the header under Identify is excluded meanwhile. So is a fan under a [hold](#holding-a-fan) below full speed, which may stop it on purpose. A pump and a fan held at full speed stay watched. The alert calls for checking the fan, connection and measured speed. The detector itself makes no corrective duty change.

## Holding a fan

A hold makes the engine run one header at a fixed duty in place of its curve. [Measure](#measuring-fans) works through holds, and Overview marks a fan under one **held**. To try one, run `fanctl-poc hold <index> <percent>` in a terminal while the engine controls the fans. `fanctl-poc --once` lists the header indices, and `--for <seconds>` sets the length, 30 seconds by default and ten minutes at most. The command needs no administrator rights. It only asks the engine, prints the header's duty, speed and both temperatures at each engine tick, and ends the hold when its time is up or on Ctrl+C.

The engine keeps a hold within its own rules, whatever asks for it:

- It holds only a header that has a profile, and only while it controls the fans.
- A pump stays at 50% or more. The header's own minimum, Start and Stop settings do not apply to a hold.
- A hold lasts ten seconds unless it is renewed, so it ends by itself when the program that asked for it is closed.
- Pause, Fan Control, sleep and exit end every hold as the fans go back to the BIOS. A header that loses its profile loses its hold.
- Every hold ends when the CPU temperature reading is missing, when the GPU's is missing and there was one when a hold began, or when either reads 100 °C, where every curve is at full duty. A hold also ends when its own header's curve goes to full duty because the curve's temperature input is missing. The engine's status message and log say "Holds ended" with the reason.

The curve keeps working unseen during a hold and takes over when it ends. If the fan then reads 0 RPM, the engine first runs it at full duty for two seconds, unless the curve wants it stopped. A fan without a speed reading gets the same restart when it was stopped before the hold or the hold ran it slower than before. A fan held below full speed raises no stall alert. A pump does, and so does any fan held at full speed. Identify on a held header runs as usual and returns to the hold.

## Managing curves and sensors

Open **Curves → Add curve** and pick Graph, Flat, Linear, Trigger or Auto. They start on CPU package. Choose Sync to follow an earlier curve with a duty offset, or Mix to combine earlier curves. Use **Additional curves** to add or remove inputs after the first two. For Subtract, select the starting duty first. Sync appears after your first curve and Mix after your second. For example, create a CPU curve and a GPU curve, then choose Mix → Maximum and assign that mix to your case fans. See [curve types](PROFILES.md#curve-types). **Duplicate** copies the selected curve's input, points and response, including pending changes. Adding and duplicating select the new curve and leave it unassigned. Edit **Name** while the curve is unassigned. On **Fans**, choose the curve for the headers you want it to control.

Use **Delete** in the Curves toolbar to remove a whole curve. **Remove** above the graph removes just one point. To delete a derived sensor, select it on **Sensors** and use **Delete** beside **Add sensor** at the bottom of the list (**Add** in narrow windows).

If an item is in use, the footer names its dependents. Reassign fans and change any Sync or Mix references before deleting their curve. For a GPU assignment, clear **Control NVIDIA GPU 0 fans** on Curves first. Change any curve inputs, averages or mixes that read a sensor before deleting it. You can stage these changes together, then **Apply** to save or **Revert** to discard them.

On **Sensors → Add sensor**, select a time average, exponential average, mix, offset or file. Offset adds a signed number of degrees to an input; Offset (%) applies a relative correction. A negative correction cannot lower an input already at 100 °C or above.

### File sensors

Choose a slot from 1 to 16. Have the producer update `%APPDATA%\mdfan\sensors\1.sensor` for slot 1, and so on. Create the sensors folder first. A `.sensor` file uses the first line; the legacy `.txt` format accepts one value only. Use one file per slot: if both exist, the reading is unavailable. Write one Celsius value such as `42.5` (0–150, UTF-8; `.sensor` also accepts a BOM, at most 64 bytes) and replace the file atomically every second. No unit suffix. A missing, unreadable, future-dated, invalid or more than five-second-old sample is unavailable at the next check. Affected curves request full duty. The demo does not read files. In demo mode, Apply runs your edits on simulated inputs in memory.

## Sensors and history

Use Sensors to add, rename or edit a derived sensor. For an average choose the source and seconds. For a mix choose the function and sources. Point a profile at the resulting name on Curves. Renaming a source updates every profile, mix, time average and EMA that uses it. The number on a live sensor comes from the running configuration. [Examples and missing-input behavior](PROFILES.md)

**History** shows up to the last hour of the current engine session, including time when the window was closed. Select temperature and fan **Series**, switch fan measurements between duty and RPM, and choose 5, 15, 30 or 60 minutes. History and Overview sparklines scroll between readings unless Windows animations are disabled. Hover over History for the nearest sample as it moves. The default shows both raw temperatures and the first fan’s duty over five minutes. The plot and legend share line patterns. High contrast uses the theme text color for every trace. Fan duty here is the sampled chip PWM output. A sensor or RPM read that is unavailable leaves a gap. With polls slower than one second, skipped seconds also leave gaps. The engine keeps reading while paused.

Raw temperatures and physical header readings survive an accepted configuration change. Fan labels update to the accepted names. Changing the derived sensor definitions invalidates earlier custom readings so a line cannot splice two definitions. A derived sensor whose inputs are missing is recorded as a gap, not as its 100 °C failsafe value. Restarting the engine starts a new history. The ring is in memory and the engine log contains events rather than a recording of the graph.

![Sensor editor and history graph](../crates/fanctl/screenshots/sensors.png)

## Import from Fan Control

In **Settings → Configuration → Import from Fan Control…**, select a JSON configuration from Fan Control’s `Configurations` folder. Both current `FanControl` and older `Main` layouts are recognized. Read both **Carried over** and **Not carried**. **Cancel** preserves existing edits. **Use this** stages the converted configuration in place of pending edits. Inspect sensors, curves, assignments, tach settings and floors, then choose **Apply** or **Revert**. To preserve the existing configuration as another preset, copy it in Configurations first.

| In the export | What mdfan does |
|---|---|
| Intel package / AMD Tctl/Tdie / first NVIDIA core, time averages, supported temperature mixes | Maps recognized IDs, resolves custom sensor dependencies, imports average/max/min/sum/subtract mixes and absolute or proportional offsets. File paths, unsupported sources, cycles and dependent curves are reported |
| Graph, Linear, Flat, Trigger, Auto | Imports recognizable percentage fields. Trigger preserves separate up and down delays. Auto uses mdfan feedback. Flat with explicit hysteresis stays a graph. Fractional duties round to whole percentages. Flat uses CPU package and rises to 100% at the critical temperature |
| Directional hysteresis, delays, ignore at limits | Imports supported response fields and uses mdfan’s sustained-window behavior |
| Per-control step rates and minimum | Imports whole-point rates with a 1,000 ms poll and reports rounding. May create a profile variant when two controls use different rates |
| Follow/sync | Resolves an enabled percent-duty leader to a shared profile. Followers share the leader’s step limits and take the highest minimum in the chain, rounded up. Whole-point or proportional Follow offsets become Sync curves before floors. Reassigning the original header later does not retarget the Sync |
| Motherboard control assignments | Matches chip identifier and channel index against the detected board. Duplicate controls, unknown chip/header, disabled/manual controls, unusable curves and an assigned pump minimum below 50% after rounding leave the affected header on BIOS control |
| Curve mixes | Imports V288 Maximum, Sum, Average, Minimum and Subtract (IDs 0–4), including nested mixes. Subtract keeps the listed order. [Sensor IDs differ](FANCONTROL-FINDINGS.md#what-the-export-numbers-mean). Unknown IDs, cycles and unresolved inputs are reported and skipped. RPM curves require calibration and are unsupported |
| Dual-purpose fan/pump connector | Defaults to pump protection. For a confirmed case fan, use **Find my fans**, check **Case fan only (allows fan stop)**, select a profile and review the minimum on Fans before applying |
| Start and Stop | Imports per-header percentages rounded up. Start defaults to one poll. Duration can be changed after import. Minimum duty and pump floors still apply |
| A maximum below 100%, optional missing-sensor handling | Omitted with review notes where recognized. Check that the fan can start and sustain its imported minimum. The window keeps saved tach settings by physical header. New headers default to tach enabled |

## Engine, tray and recovery

### The tray and stopping the engine

Select **Sensors → Tray icons** to pin a temperature. Check a sensor to show it or uncheck it to remove it.
For a pinned sensor, choose its **Change color** row to open the themed color picker. Drag the hue strip and color square or enter a hex value. Use **Apply** in the picker to stage the color, or **Cancel** to discard it. Click **Apply** in the main window to save the current
configuration. The [TOML file](CONFIG.md#temperature-tray-icons) accepts exact
hex colors. Each icon shows rounded degrees Celsius. Hover for the sensor name.
Windows may initially put new icons in the notification overflow. The engine
keeps them updated while the editor is closed. Fan Control import carries over
recognized sensor IDs and the RGB portion of the exported colors.

Pinned temperatures appear during normal control. During startup, pause, recovery or a configuration error, the main icon returns so you can read the engine status. When a temperature icon is visible, it replaces the main icon. Every number
supports the same clicks and menu. Notifications use the first available
temperature icon. Removing the last sensor brings back the main icon.

Left-click the tray icon to open the window. The right-click menu has **Open mdfan**, **Pause control (fans back to BIOS)** or **Resume control**, a **Configuration** submenu, and **Exit (fans back to BIOS)**. The tooltip shows the CPU and GPU temperatures while the engine controls the fans, and otherwise its state, for example "paused, fans on BIOS control" or "header recovery needed, see the window".

- **Pause** hands every header back to BIOS control. The engine keeps reading sensors and stays paused, also through sleep, until you resume.
- **Update available…** appears only when a newer mdfan is out. It opens the window on Settings.
- **Exit** hands back every header this engine took, confirms each by reading its mode, and ends the engine. Overview then shows **The engine is not running** with the engine's last message and a **Start the engine** button, which runs the logon task again. The window that was open stays out of the way: it never restarts an engine you exited. A window opened later starts the stopped engine itself, as that button does, unless **Start the engine when this window opens** is off in Settings (below). If it does not start the engine (the setting is off, or the start failed), a window opened after the engine exited has no such message; it reads the hand-back record (below) instead and says either that the fans are on the motherboard's own control or which headers may still be under manual control. While the engine is stopped, the Fan Headers card follows the same record: listed headers read **Unconfirmed**, the others **BIOS control**. If a header could not be handed back, the message says how many and the log names it; the engine still exits, and the header keeps its hand-back record (below), so run the recovery command.
- **Closing the window** only closes the editor. The engine keeps controlling the fans.

### Hand-back records and recovery

Only one writer can take the headers across all Windows sessions: the engine, `fanctl-poc set` and `fanctl-poc release` share one machine-wide lease, so the recovery command fails with "another mdfan hardware writer is active" while the engine runs. Stop requests reach the engine across sessions. Setup and Uninstall verify the installation tree and block new writers while they replace or remove program files. The lease, Setup's maintenance lock and the engine's stop request are named objects that only administrators and SYSTEM can open. If a program that is not running as an administrator creates one of those names first, the engine (or Setup) refuses to start and names the object in a message and the log; end that program or restart Windows. A maintenance lock made by such a program is ignored by the engine.

Before its first write to a header, the engine records the header's index in the `PendingHeaders` value under `HKLM\SOFTWARE\mdfan`. The record is cleared only when a hand-back completes and a later read shows automatic mode. A killed engine leaves its records behind, and an outstanding record makes `mdfan-engine stop` and `uninstall` refuse to continue; Setup first tries to clear it with the recovery tool ([below](#setup-upgrade-and-uninstall)).

At startup, before any other hardware write and while it holds the writer lease and the bus lock, the engine hands back every recorded header, including headers the current configuration does not assign:

- **While Fan Control runs, the process scan is incomplete or the bus stays busy,** it writes nothing and checks again every five seconds. While Fan Control runs or the scan is incomplete, Overview shows **Control is paused** with that reason. Once Fan Control is confirmed absent, the engine checks the headers right away. While the bus is busy, Overview shows **The engine is starting** with a message that starts "Checking headers recorded by an earlier process: the bus is busy", and the tray tooltip says "starting".
- **Each recorded header** gets the complete firmware request, writing back its current command, even when its mode bit already reads automatic. Its record is cleared after a following read confirms automatic mode.
- **If a header cannot be confirmed, or the records cannot be read,** the engine enters the recovery-needed state: it makes no manual writes, never reports that header as BIOS control and retries every five seconds. Overview shows **Header recovery needed** with the message "Recovery needed: exit mdfan from the tray, then run `fanctl-poc release all` as administrator", the affected headers and the reason; the tray tooltip says "header recovery needed, see the window".

![Overview in the recovery-needed state (demo data)](../crates/fanctl/screenshots/overview-recovery.png)

To recover: exit the engine from the tray, close Fan Control, then run `.\fanctl-poc.exe release all` in an administrator terminal in the installation folder. The steps are in the [README](../README.md#give-the-fans-back-to-the-bios). `release all` records every board header before it touches any, sends each recorded header the complete firmware request, leaves an unrecorded header that already reads automatic untouched, and prints one line per header. A header's record clears only after its release transaction completes and a later read shows automatic mode; a failed transaction keeps the record even when the mode bit already reads automatic. The command exits 1 and asks you to run it again or reboot when any header fails. `release <idx>` does the same for one header. Both refuse to run while Fan Control runs. If PawnIO has been removed, run the mdfan setup: it installs the bundled PawnIO and runs `release all` for you (below). Running `release all` yourself after reinstalling PawnIO works too.

### When the hardware does not open

At logon the PawnIO service may not be running yet, its driver may still be loading, or another program may hold the ISA bus. The engine then stays running with no fan controlled and tries again: every 2 seconds for the first 30 seconds, every 10 seconds up to five minutes, then once a minute. Overview shows **The engine could not read the hardware** with a message that starts "Waiting for the hardware (attempt N, next in S s)" and ends with the reason; the tray tooltip says "waiting for the hardware". If an earlier process left headers recorded, the message names them: they stay unconfirmed until the hardware opens, and the engine hands them back before anything else once it does. To release them sooner, exit mdfan from the tray and run `fanctl-poc release all` as administrator. Tray Exit, `stop`, Setup and the end of the session stop a waiting engine as usual.

Some failures are not retried, because they need you to act: an unsupported board or Super I/O chip, PawnIO not installed, a `PawnIOLib.dll` that non-administrators can change, or a PawnIO DLL without the expected functions. Overview shows the reason as before; fix it and start the engine again. A permission check on the DLL that could not run is retried, and every attempt checks again.

If the CPU temperature source cannot be opened at start on a supported CPU, the engine runs without it and tries again on the same schedule. Until it works, fans whose profiles read the CPU temperature run at full duty (the missing-sensor failsafe), and the others are controlled.

### Logon task and exit codes

By default, the **mdfan engine** scheduled task starts `mdfan-engine.exe` elevated at the installing user’s interactive logon. The task allows battery operation, has no execution time limit and never starts a second instance. Task Scheduler is configured for three retries at one-minute intervals. The engine also supervises the controller directly, including when started by hand. After an unexpected controller exit it waits 250 ms before trying to start another controller. It allows three retries, resetting the count after a run lasting at least one minute. The replacement checks the writer lease and maintenance lock and recovers recorded headers on startup. A deliberate stop disarms the quick restart. Ending the whole process tree prevents it.

Task Manager can show three copies of `mdfan-engine.exe`: the supervisor, the controller (`--control`) and the NVIDIA worker (`--gpu-worker`). Use tray Exit to stop them together. Elevated child launches require a protected installation; a user-writable build directory is refused. If the NVIDIA worker stops responding, the controller discards that connection and retries with a new worker. [NVIDIA recovery](NVIDIA.md#interrupted-control) also applies during driver updates. An unconfirmed NVIDIA hand-back blocks the engine's stop and uninstall checks until recovery or a Windows restart.

Tray Exit, `stop`, `uninstall`, Setup and the end of the session are deliberate stops: the engine exits with code 0 even when a header could not be handed back, so the task does not restart it while you run the recovery command. The log, the status block and the `PendingHeaders` record carry the failure instead. If the hand-back itself panics, the engine logs the panic and retries once for every header in `PendingHeaders`, clearing a record only after an automatic-mode readback. A deliberate stop keeps exit code 0 when that retry confirms every header and exits 1 when it does not. Exit code 1 means the control timer failed, the engine panicked, its message loop ended without a request, or it could not start (for example another mdfan writer or Setup held the writer lease, or the status block or its window could not be created). Whether Task Scheduler counts a nonzero exit code as a failed run, rather than only a failed launch, has not been verified on a live install.

A second launch of the window waits up to three seconds for the existing window and reports a failure if it cannot confirm the editor lock or locate the window. Demo and live windows have separate single-instance mutexes.

### How the engine protects the fans

The engine checks the board identity before opening hardware and verifies chip name and capacity. On the first eligible control tick, assigned fans that need a never-seen GPU reading immediately receive full duty. Other profiles start from their own inputs. During control, a failed reading uses its last good value for up to three seconds. On the next tick after that grace expires, or immediately for a source with no good reading, every assigned fan depending on that source receives full duty. Recovery starts once the source has delivered fresh readings without a gap for three seconds, then follows the profile's normal downward response. The default needs no GPU reading. The GPU worker restricts DLL dependency lookup to System32 and opens NVML from its full System32 path. Before loading `PawnIOLib.dll` the controller checks, without starting any other program, that the DLL and every folder above it have a trusted owner, grant no write, delete or permission rights to other accounts and contain no reparse point. If the DLL fails that check, nothing is controlled and Overview shows **The engine could not read the hardware** with "PawnIO could not be loaded: … can be changed by non-administrators, so mdfan will not load it (…). Reinstall PawnIO into its default Program Files folder". If the check itself cannot run, the message says instead that the permissions "could not be checked". `fanctl-poc` applies the same check. Programs the elevated engine starts itself (schtasks, Windows PowerShell for task registration, Explorer to open the window) start with a cleared environment built from the system: the Windows, system and program folders Windows reports, `ComSpec`, a `PATH` of System32 folders only and, for PowerShell, only its own module folder. Nothing comes from the user's environment. A driver without that NVML installation reports an unavailable GPU.

The engine arms its polling timers before taking any header. A timer failure triggers hand-back and a failed exit. During control, the engine saves each header under the same bus lock as its first write. A firmware takeover starts a new save on reacquisition; the earlier save, and with it the hand-back that clears the header's record, stays until the new save succeeds. If a write fails, the engine immediately attempts to restore the header and clears the cached duty. An unconfirmed restore retains the saved state for retry. It tries to restore automatic mode when an assignment is removed, on Pause, Fan Control detection, tray Exit, a handled panic, uninstall and Windows session end. A paused engine retries failed hand-backs at roughly five-second intervals. It checks for `FanControl.exe` every hardware poll, before a manual write, and again after acquiring the bus lock right before it takes a header. Fan Control can still start after that last check. An incomplete process scan also pauses control. Both cases require a successful scan showing Fan Control absent before automatic resume. A manual pause lasts until resumed. If headers recorded by an earlier process are still unconfirmed when you resume, the engine leaves the pause, makes no manual write, keeps checking and takes control once they are confirmed. Use **Pause** on Overview or **Pause control** in the tray menu to pause again meanwhile. When Overview shows **Header recovery needed**, only the tray offers it. The same works while the engine starts normally: it then takes no fan until you resume. Pause mdfan before launching Fan Control to avoid a handover race. On suspend the engine releases its headers, CPU and pump headers first, retrying failures until one 1.5-second deadline before it acknowledges. A header that still cannot be given back keeps its save and recovery record through sleep and wake, and the status names it. On wake it rebuilds the response and sensor windows and checks for Fan Control before reacquiring. A user pause survives sleep. Repairing a configuration during suspend leaves the headers with firmware until wake.

**If a fan stays at one duty after exit**, inspect the engine log and use the [recovery steps](../README.md#give-the-fans-back-to-the-bios). Forced termination and failed restore operations can leave manual mode active. The window and engine check the security owner and write permissions on status and history mappings. Overview reports unconfirmed ownership when telemetry is stale or missing. Paused and configuration-unavailable messages claim BIOS control only for headers whose latest mode read is automatic and name the others. A write or hand-back failure is shown even while a refused configuration is also reported. A failed write clears the applied-duty display and raises an error. If its rollback, or a hand-back, also fails, the header shows **Unconfirmed** instead of the mode and PWM sampled before that transaction until the next successful mode read. Stall detection uses RPM sampled in manual mode with sufficient duty before and after the sample. Only missing inputs used by assigned profiles raise a failsafe warning.

### Setup, upgrade and uninstall

Setup accepts only `Program Files\mdfan` and checks that the installation tree contains no files that non-administrators can change and no reparse points. On an upgrade it asks the running engine to stop. If a header's hand-back is still unconfirmed (a nonzero `PendingHeaders`) and no engine or other mdfan writer is left running, Setup repairs it before copying any file:

1. It installs or upgrades PawnIO with the bundled installer, exactly as below. If PawnIO cannot be made available, it stops.
2. It runs the installed `fanctl-poc.exe release all`, after checking that only administrators can change the installation tree. If the installed tool is missing, it uses the copy inside this setup instead, staged into the installation folder and checked like the PawnIO installer (install-tree check, then SHA-256). The tool needs the writer lease, so Setup lifts its maintenance lock for this one run and takes it again afterwards.
3. It asks any engine to stop again and reads `PendingHeaders`. Only when the tool exited 0 and the record reads clear does the install continue. Setup never clears the record itself.

Otherwise Setup stops with a message naming the tool, and the tool's output is in `%LOCALAPPDATA%\mdfan\setup-recovery.log` (also in the Setup log). The usual causes are Fan Control running, a header that does not confirm automatic mode, or a PawnIO install that needs a restart first. An unattended setup does the same without prompts and exits with a nonzero code on failure.

Setup bundles the official PawnIO installer. After the old engine has stopped, and before any mdfan file is copied, it compares the installed PawnIO's version with the bundled one:

- PawnIO missing: Setup runs the bundled installer with `-install`, adding `-silent` for an unattended setup. The Ready page says so beforehand, and PawnIO's own window may appear.
- Installed PawnIO older than the bundled one: Setup upgrades it the same way. A PawnIO older than the oldest version the bundled installer can upgrade in place, or one whose version cannot be read, is left as it is and the reason is written to the Setup log.
- Same or newer: nothing changes.

If the PawnIO installer fails, or PawnIO is still missing or older afterwards, Setup stops with a message (nonzero exit code when unattended) and installs nothing of mdfan. When PawnIO asks for a restart, Setup offers one at the end. Uninstalling mdfan never removes PawnIO.

After copying the files it registers the logon task and waits for the new engine to report running or paused; a refusal, a timeout or an engine that reports an error at startup makes Setup exit with a nonzero code.

Uninstall only checks the installation folder before its confirmation prompt, so cancelling there changes nothing. After you confirm, it runs `mdfan-engine uninstall --quiet`, which stops the engine, checks the `PendingHeaders` record and removes the logon task; a task that is already gone counts as removed. If that fails, Uninstall stops and deletes no file. When a hand-back record is outstanding, the message asks you to run the mdfan setup once (it installs PawnIO if needed and hands the fans back), then uninstall again: the uninstaller does not carry PawnIO, so it cannot run the recovery itself. Otherwise it says "Uninstall stopped. The engine could not confirm hand-back and task removal. The recovery tools remain installed. See the engine log." User configurations and the log are kept.

For a manual installation, put all three release executables together in `%ProgramFiles%\mdfan`. From an administrator terminal in that folder:

| Command | What it does |
|---|---|
| `mdfan-engine install` | Stops a running engine, registers the logon task and starts it, then waits up to 45 seconds for the new engine to confirm startup. Task registration stages its XML in the verified folder and takes the task's account from the Windows token |
| `mdfan-engine stop` | Asks the engine to stop and waits up to 30 seconds. Fails with "Unconfirmed hand-back for header indices […]. Run fanctl-poc release all before maintenance." while a record is outstanding |
| `mdfan-engine uninstall` | Stops the engine like `stop`, then removes the logon task |

These commands accept `--quiet`: no message box, the result goes to the engine log, and the exit code is 0 on success and 1 on failure. From a non-administrator prompt they request elevation, wait for the elevated command and return its exit code; a declined prompt returns 1.

## Settings and updates

**Engine → Start at sign-in** reads the installed Windows task each time you open Settings. Choose **Off**, **Immediately** (the default), **10 s**, **30 s** or **60 s**, or enter 1–3600 seconds under **Custom** and press **Set (s)**. Approve the Windows administrator prompt to change the trigger. The window reads the task back after the attempt. If it cannot verify the installed task for this account, the controls are unavailable.

Task Scheduler can start the engine at sign-in without waiting for Windows to process the Startup folder. The delay applies only to sign-in. **Off** leaves the task available for manual starts and does not stop an engine already running. Setup migrates an older disabled mdfan task to **Off** with on-demand starts available. It preserves the trigger choice on upgrades but starts the engine immediately to verify installation. To start only on request, turn off both sign-in and window-open startup.

Choose Acrylic (default), Mica or Off in **Appearance**. **Engine** has **Start the engine when this window opens** (default on): when the window opens and finds no running engine, it runs the engine's logon task once, as Overview's **Start the engine** does, and shows "Starting the engine…" or why the start failed. It decides once, right after its first look at the engine's status, and leaves the engine alone when:

- the setting is off, or the window is the demo or a timed smoke run (`--seconds`);
- the engine is not off: it publishes a fresh status (running, paused, starting, failed or with a config error);
- mdfan Setup is running (its `Global\mdfan-setup` lock exists) or the maintenance barrier `Global\mdfan-file-maintenance` exists, which Setup and the PawnIO helper hold while they replace the programs or the driver. An unelevated window cannot tell the real barrier from the same name taken by another program, so it treats either as busy; the same goes for a lock it cannot inspect. The download and checks before Setup starts are not detected;
- this start shows a failed update or a PawnIO install result on Settings (a failed reopen after an update does not hold it back: Setup already started the engine).

A tray Exit made while the window is open stays in effect: the window does not decide again until it is opened again. The window saves these settings and its placement separately from fan configurations. **About** shows the version and links to the repository, config folder and logs. The page scrolls when the window is too short for all of it.

Automatic update checks default to on. A live window checks at startup and every 24 hours while it stays open, at most once per 24 hours across windows, and also offers **Check now**. The tray looks for a newer mdfan too, once a day while the engine runs, also with the window closed. It announces each version once and keeps **Update available…** in its menu until you update. Both open the window on Settings; nothing installs by itself. The elevated engine starts `mdfan.exe --check-update` for this two minutes after it starts and then every hour, with the signed-in user's normal rights. That program goes online only when a day has passed since the last successful check, and not at all when automatic checks are off. The tray does not check PawnIO. It also cannot check when User Account Control is off, the engine runs under another account than the desktop, or the Windows **Secondary Logon** service is disabled; the window still does. An offer is for a newer Windows x64 release with the expected installer filename and repository URL. Apply or revert edits before choosing Install. Windows elevates the protected installed helper. It rechecks the offered release, downloads to a unique protected directory under Program Files, and verifies the positive byte length (at most 128 MiB) and SHA-256 there. The helper's programs (Windows PowerShell for the installation check and the waiter, and through it Setup) get the engine's system-built environment, plus the account's profile folders, where Setup and the engine write their logs, and `TEMP` in that protected directory, where Setup unpacks itself; nothing comes from the user's environment, and PowerShell runs with `-NoProfile -NonInteractive`. A system process waits for Setup, removes the staged directory with anything Setup left in it, and then records Setup's exit code in `update-result.txt` in the installation folder. When that record shows a failure and the window is still older than the version Setup tried to install, the next window start opens on Settings once with the failure and its exit code ("The update to mdfan … failed: Setup exited with code …"); later starts check for updates as usual. The updater passes `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE /LOG="<staging directory>\setup.log"` and closes the window after launch; Setup logs inside the new staging directory, so no other program can hold its log open. At the end Setup asks Explorer to reopen the window unelevated and records the outcome in `update-relaunch.txt` in the installation folder. Just before it exits, Setup copies its log to `update-setup.log` in the installation folder (also when an older version's updater started it without `/LOG`, logging to the staging directory as its `TEMP`); if that copy fails, for example because a viewer holds the file, the update goes on, the previous `update-setup.log` stays, and the failure is noted only in the staged log, which is removed. If the window could not be reopened, the next window start says so once on Settings, with the reason.

When the two files in the installation folder change:

- `update-relaunch.txt` is deleted once Setup has verified the installation folder as admin-only, before it changes anything else, so an earlier record never speaks for a later attempt. It is written again only at the end of an update that installed the programs: by `mdfan.exe --relaunch-unelevated` with `relaunch=ok` once the window's single-instance lock appears (within 10 seconds of Explorer accepting the request) or `relaunch=failed` with the reason, or by Setup with `relaunch=failed` when the engine did not start (no reopen is tried), the helper could not run, or it failed without leaving a record. An update that fails earlier leaves no record; the waiter's `update-result.txt` reports that failure.
- `update-setup.log` is replaced at the end of every update Setup ran with `/UPDATE` that got past the folder check, whether the update worked or not. An update refused before that check (Setup started outside `Program Files\mdfan`, or the folder failed the check), or one that never started Setup, leaves the previous log in place.

Check Overview and the engine log after an update.

![Settings showing a failed standalone update (demo data)](../crates/fanctl/screenshots/settings-update-failed.png)

The same checks look at the PawnIO driver. The window reads PawnIO's `DisplayVersion` from the 64-bit `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO` key and the latest release of [namazso/PawnIO.Setup](https://github.com/namazso/PawnIO.Setup) from GitHub's releases API. The PawnIO line in **Updates** shows the installed version and offers **Install PawnIO …** only when the release is strictly newer, or when PawnIO is missing. An unreadable version gets no offer. A PawnIO older than the oldest version its installer upgrades in place (`UpgradesFrom` in `installer/pawnio.ini`) gets no offer either; install that one from [pawnio.eu](https://pawnio.eu). The engine itself never goes online.

![Settings offering a newer PawnIO release (demo data)](../crates/fanctl/screenshots/settings-pawnio.png)

Apply or revert edits before choosing **Install PawnIO …**. Windows elevates the protected installed helper, which is told only to install PawnIO. The helper:

1. Fetches the latest release again and repeats the version decision.
2. Downloads `PawnIO_setup.exe` (at most 32 MiB) to a unique protected directory under Program Files. It checks the size and GitHub's SHA-256 digest when the release lists one.
3. Has Windows verify the Authenticode signature, including revocation of every certificate except the root. If the revocation servers cannot be reached, it stops; try again later.
4. Requires the signing certificate's subject to have `CN=namazso.eu` and `O=namazso`, and the file's product version to be at least the release version.
5. Notes whether the engine was running or paused, from a fresh status block as Overview reads it. Then it takes the maintenance lock Setup uses, runs `mdfan-engine stop --quiet` and requires the `PendingHeaders` hand-back record to be clear. Without a confirmed hand-back it stops before running PawnIO's installer.
6. Runs `PawnIO_setup.exe -install -silent`, then reads `DisplayVersion` again.
7. Starts the engine with `mdfan-engine install --quiet` if it was running or paused before and PawnIO is still installed, even after a failed PawnIO install. A paused engine comes back running, because a pause lasts only until the engine exits. An engine that was not running stays stopped. If PawnIO is gone, the engine stays stopped and the fans stay under BIOS control.

The engine stop and start and PawnIO's installer run with the same system-built environment as the updater's Setup, with `TEMP` in the protected staging directory. The helper never uninstalls PawnIO. It removes the staged file and directory, then writes the outcome to `pawnio-result.txt` in the installation folder. The window shows that result when the helper exits. A failure, or exit code 3010 (restart Windows to finish), that no window has shown yet appears once on Settings at the next start.

Demo mode disables both checks. [Release assets and the update manifest](RELEASING.md)
