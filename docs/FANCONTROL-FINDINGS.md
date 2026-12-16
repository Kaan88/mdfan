# Historical observations of Fan Control V288

For the current conversion workflow and limitations see [Import from Fan Control](USING-MDFAN.md#import-from-fan-control). For timing and missing readings see [How profiles work](PROFILES.md).

mdfan was written to replace [Fan Control](https://github.com/Rem0o/FanControl.Releases) (V288) on one machine. This
page collects what we found along the way, for people doing the same.

## Method, and the one rule

Fan Control is closed source. Its licence allows personal use and **forbids decompiling and reverse-engineering**.
Everything here comes from:

- watching what it does on the hardware: `fanctl-poc --once` and `fanctl-poc log` read the fan chip's registers while
  Fan Control runs (reading is safe, both hold the shared ISA bus mutex);
- the user's own Fan Control config files (`Configurations/*.json`);
- Fan Control's public help texts in [Rem0o/FanControl.i18n](https://github.com/Rem0o/FanControl.i18n) (MIT), quoted
  below.

Contributions must stay inside the same rule: **don't decompile Fan Control, and don't paste code or internal names
obtained that way.** Where its behaviour matters, observe it (see "Parity check" below).

## Finding 1: fans without a working tach run at 100 %

**Symptom.** After updating Fan Control, three case fans ran at full speed all the time. The same had happened with
an earlier update.

**Setup.** The three fans are budget fans on SYS_FAN2, SYS_FAN4 and SYS_FAN5. They spin and follow their PWM duty
normally, but their tach reads **0 RPM** on those headers (see finding 2). Their controls had a **Start %** and
**Stop %** set (e.g. 45 / 19).

**What happens.** With a Start/Stop threshold configured and the fan's RPM reading 0, Fan Control treats the fan as
stopped and keeps raising the duty to start it, ending at 100 %. Its help texts describe the settings as
*"Fan curve percentage (%) threshold for the fan to start spinning"* and *"... to stop spinning"*. Removing the RPM
pairing did not help.

**Workaround.** Set **Start % = 0 and Stop % = 0** on those controls. The fans then follow their curves again.

Reported upstream as [FanControl.Releases#4310](https://github.com/Rem0o/FanControl.Releases/issues/4310).

mdfan has no start/stop kick logic at all, so it cannot hit this.

## Finding 2. RPM readings vary with the connected fan

The reference capture showed 0 RPM on several MSI MPG Z790 Carbon WiFi headers, even though
the connected fans followed their PWM duties. HWiNFO showed the same readings, and other fans
reported speeds on every header.

Use **No tach** on the Fans page for a fan without a speed signal. A zero reading on a header
and fan configured for speed reporting is shown as unavailable.

## Finding 3: starting Fan Control takes headers into manual mode

`fanctl-poc --once` before and after starting Fan Control (`balanced` profile) showed the controlled headers switch
from the BIOS's automatic mode to **manual**; in that snapshot the pump read manual at 100 %. Taking manual control is
expected for a fan controller.

**Exiting does not hand them back.** `fanctl-poc --once` right after exiting Fan Control from the tray:

| Header | PWM % | Mode |
|---|---|---|
| CPU_FAN | 20.0 | manual |
| PUMP_FAN | 100.0 | auto |
| SYS_FAN1 | 24.7 | manual |
| SYS_FAN2 | 29.8 | manual |
| SYS_FAN3 (empty) | 0.0 | manual |
| SYS_FAN4 | 27.8 | manual |
| SYS_FAN5 | 29.8 | manual |
| SYS_FAN6 (empty) | 50.2 | auto |

Every controlled case header stayed in **manual**, at a fixed duty, with nothing adjusting it any more; an empty header
was left manual at 0 %. These were the same duties as the first snapshot of that day, before that Fan Control session
started: exit appears to restore what it found at startup, and what it found had itself been left manual by an earlier
session. Until something writes the mode back, the fans no longer respond to temperature at all. mdfan’s engine attempts restoration during orderly exit, pause, handled panic and session end. A forced termination or failed restore can leave manual mode active. See the [recovery procedure](../README.md#give-the-fans-back-to-the-bios).

## Finding 4: resource use

Fan Control V288, freshly started with the Controller group off, used **4.2 % of one core and 124 MB** of private
memory. The mdfan PoC, reading every sensor once a second, used **0.18 % and 28 MB**; the mdfan UI with its window open and its
values updating each second **0.07 % and 12 MB**, minimised 0.001 % (process cycle counter, 30 s each).

## How Fan Control's settings map to mdfan

The engine ports CoolerControl algorithms. The demo and tests use the fuller `Config::example()` fixture. Fresh installations use board-specific `Config::generic_for` defaults and CPU temperature. The table records the original feature mapping.

| Fan Control | Help text | mdfan |
|---|---|---|
| Graph curve, points | "applies a custom function based on a temperature source" | `[[profile]]`, `speed_profile` (linear interpolation; 100 % at 100 °C is forced as a failsafe, as in CoolerControl) |
| Control **Step up / Step down** (%/s) | "Rate at which the control can change its percentage per second (%/sec)" | `step_size_max` / `step_size_max_decreasing` (per tick; with the 1 s poll that is %/s) |
| Curve **Hysteresis up / down** (°C) | | `deviance` / `deviance_decreasing` (mdfan addition; CoolerControl has one value) |
| Curve **Response time up / down** (s) | | `response_delay` / `response_delay_decreasing` (mdfan addition) |
| Curve "Ignore hysteresis at limits" | | **ported** as `ignore_hysteresis_at_limits` (below) |
| Control **Minimum %** | | channel `min_duty` (the pump also never goes below 50 %) |
| Control **Start % / Stop %** | "threshold for the fan to start / stop spinning" | **not ported** (finding 1) |
| Control **Offset** | "Offset applied to the selected fan curve in percentage (%)" | not ported |
| **Sync** curve ("Follow Back") | "will output the same % as the selected control" | assign the same profile to each fan |
| **Time Average** sensor (s) | "averages the selected sensor over a set amount of time" | `TimeAverage`, `time_window_seconds` |
| **Mix** sensor: average, max | "applies a function to the selected temperature sensors" | `Mix`, `mix_function = "avg"` / `"max"` (also `min`, `sum`, `delta`) |

**Separate up and down values.** The measured profile used hysteresis 2 °C up / **4 °C down** (pump 5 °C) and
response time 3 s up / **8 s down** (pump 10 s): the slow way down is what keeps it calm. CoolerControl's function has
one deviance and one response delay, so mdfan adds `deviance_decreasing` and `response_delay_decreasing`; left out,
they fall back to `deviance` and `response_delay`, so CoolerControl-style configs behave as before. This is the one
Fan Control feature adopted as an improvement rather than for parity. The rest of its timing (see the plugin run
below) is not copied.

**Ignore hysteresis at limits.** In mdfan, `ignore_hysteresis_at_limits` lets a Standard
function apply a new duty at a curve endpoint once the input holds there for the full
response window of its direction. The hysteresis band is bypassed at that point. Step limits
still apply, and a spike that ends inside the window is discarded. The setting defaults to
off when omitted and is enabled in the built-in profiles.

**How the delay decides (mdfan change).** CoolerControl accepts a change when the *oldest* reading in the delay window
is outside the band. A spike nearly as long as the window reaches that slot after it has already ended, and is applied
late: the same flaw the plugin run shows in Fan Control. mdfan accepts a rise only when **every** reading in the up
window is above the band, and applies the lowest of them (the level that held throughout); a fall likewise with the
down window and the highest reading. A spike that ended, or noise that flips sides of the band, is never applied. The
tests `a_spike_that_ended_within_the_delay_is_never_applied` and `noise_flipping_sides_of_the_band_is_never_applied`
in `crates/fanctl-engine` cover it.

## Fan Control's other curve and sensor types

Fan Control offers more types than the `balanced` profile uses. Their help texts, and where mdfan stands:

| Type | Help text | In mdfan |
|---|---|---|
| Flat curve | "applies a fixed %" | Fixed duty with a monitored failsafe |
| Linear curve | "applies a linear function based on a temperature source"; below the minimum temperature the minimum speed, above the maximum the maximum | Linear holds both end duties outside the interval |
| Trigger curve | "will hold its fan speed until one of the two changing point is triggered": idle speed below the idle temperature until the load temperature is reached, load speed above the load temperature until it falls back to the idle temperature | Trigger with sustained crossings |
| Auto curve | "will automatically adjust itself to match the given load temperature" | Auto with load-zone feedback |
| Mix curve | "applies a function to the selected fan curves" | Multi-input Mix using CoolerControl arithmetic |
| Sync curve | see above | Sync follows a named curve with optional relative or absolute offset |
| Offset sensor | "allows to offset an existing sensor" | Signed degrees or percent |
| File sensor | "reads data from a given file" | Numbered Celsius files with freshness checks |
| Time Average sensor | see above | **ported** |
| Mix sensor | see above | **ported** (Fan Control's "subtract" is first minus the others; CoolerControl's Delta is max minus min, not the same) |

## Parity check: comparing mdfan with Fan Control

To check that mdfan behaves like Fan Control, record Fan Control's real output and replay the same temperatures
through mdfan's engine:

1. With Fan Control running your profile, in an administrator terminal:
   `fanctl-poc log parity\fc-trace.csv` (one row per second: CPU and GPU temperature, and each header's RPM, PWM and
   manual bit).
2. Vary the load meanwhile. `python -I tools/parity_load.py --phases parity\phases.csv --gpu-cmd "<FurMark command>"`
   runs a 24-minute schedule (idle, full and half CPU, GPU, both, cooldowns, and 15 s on/off bursts that exercise
   hysteresis and response time) and logs when each phase starts. FurMark 2's command line works well for the GPU
   phases: `furmark.exe --demo furmark-gl --width 1280 --height 720 --vsync 0 --no-score-box --disable-traces`.
3. Stop the log with Ctrl+C, then:
   `cargo run --release -p fanctl-engine --example replay -- parity\fc-trace.csv [--config your.toml] --out parity\merged.csv`

The replay prints, per header, the mean and worst difference between mdfan's duty and Fan Control's, the bias, how
often they agree within ±2 % and ±5 %, and whether mdfan leads or lags. `merged.csv` holds both series for plotting.

Caveats: Fan Control reads its sensors at slightly different moments than the logger, so expect small noise; the
PWM register is 0-255, so a percentage is only accurate to about 0.4 %.

**Result of the real-load run** (24 minutes, `balanced` profile): Fan Control trails mdfan's engine by about 4 s on
rises and 8 to 10 s on drops, which is its separate up/down response times. The case fans agreed within ±5 % 91 to
95 % of the time, the pump 77 %, the radiator 73 %. That lag is not copied; only the separate downward values are
(see above).

## Every curve and sensor type, measured with a plugin

To see how each Fan Control type responds without touching real fans, [tools/fancontrol-parity-plugin](../tools/fancontrol-parity-plugin)
adds two scripted temperature sensors and eleven virtual controls to Fan Control, using only its public plugin API.
One curve of each type drives one virtual control, and the plugin logs every percentage Fan Control sets. Sensor A
follows a 28-minute program (settle, slow ramp, steps, ±1 °C and ±3 °C noise every 2 s, ramps through thresholds, a
3 s spike, eight 15 s bursts, a slow 30 to 95 °C swing, 20 s missing, final settle); sensor B is a slow sine. Fan
Control V288 updated about once a second. The recording is
[docs/data/fancontrol-types-trace.csv](data/fancontrol-types-trace.csv).

Test settings: Graph = the `balanced` radiator curve (hysteresis 2 °C up / 4 °C down, response 3 s up / 8 s down,
step 4 %/s up, 2 %/s down); Linear 40 to 80 °C → 20 to 100 % (hysteresis 2 °C); Trigger idle 30 % at 50 °C, load 80 %
at 70 °C; Auto idle 50 °C, load 75 °C, 20 to 100 %, step 2, deadband 3; Mix curve of Linear and Trigger; Offset +5;
Time Average 20 s; Mix sensor of A and B with "allow missing sensor".

What it showed:

| Behaviour | Observed | For mdfan |
|---|---|---|
| **Response time delays a spike, it doesn't filter it** | A 3 s spike from 45 to 85 °C: the Graph curve did nothing during the spike, then started rising the moment the temperature had already dropped back to 50 °C. It climbed at 4 %/s to the 85 °C value (51.25 %) and took 13 s to come back down: about 20 s of fan noise for a spike that was over. | **Not copied.** mdfan applies a change only if it held for the whole delay window, so a spike that ended is never applied (see above). |
| **Hysteresis leaves a steady offset** | Rising slowly to a constant 90 °C, the Graph curve stayed at 58.6 % where the curve gives 61 %: the last temperature it applied was 89.2 °C, and 90 °C is inside the 2 °C band. The slow 30 to 95 °C swing peaked at 71.7 % instead of 82 % for the same reason. | **Not copied.** The same band holds in mdfan, but with threshold hopping on (the default) the safety latch applies the level that held after the inactivity latch fires, so a steady temperature ends on the curve. |
| **Hysteresis and response time do filter noise** | ±1 °C noise every 2 s: Graph, Linear and Trigger never moved. ±3 °C: Linear (2 °C hysteresis, 1 s response) changed 20 times in 40 s between 54 and 66 %; Graph (3 s response) never moved. | Same as CoolerControl's deviance and response delay. |
| **A missing sensor freezes its fans** | For the 20 s sensor A was missing, Fan Control stopped writing every control that depends on it: they held their last value without any warning. The Time Average sensor kept reporting its last value; the Mix sensor carried on with B alone, so its value jumped from 66.2 to 62.0. | **Not copied.** After the raw-source grace, an unavailable input forces 100% through every dependent mix and average. Fresh readings must return consistently before recovery. |
| **Trigger and Auto forget their state after a dropout** | When sensor A came back at 70 °C, the Trigger curve restarted at its idle 30 % (it had been at 80 %), and Auto restarted at its 20 % minimum (it had been at 75 %), although the temperature hadn't changed. | **Not copied:** a sensor glitch must not slow fans down. Trigger resumes high inside the band. Auto follows the recovered temperature after the failsafe clears. |
| **Trigger thresholds** | Switched to load at 70.9 °C on a 0.5 °C/s ramp and back to idle at 49.3 °C on the way down, about 1 to 2 s after crossing; a step from 80 to 60 °C (between the thresholds) kept it at load. | Trigger supports a configurable delay on both crossings. |
| **Auto** | With a temperature that doesn't respond to the fan, Auto moved quickly: 20 → 90 % within 1 s of the spike, and back to its 20 % minimum within 1 to 5 s of falling below its idle temperature. After the spike it stayed at 94 % for 7 s. At a constant 70 °C it settled at 76 %. | The mdfan loop has its own response and overshoot rules. |
| **Linear, Flat, Offset, File, Mix curve** | Linear followed its line, with 1 to 2 s latency. Flat stayed at its value. Offset added exactly 5. File read the value written to the file with about 2 s latency. Mix curve function 0 = **Max** of the curves. | Linear holds the endpoint; Mix uses CoolerControl arithmetic. |
| **Time Average, Mix sensor** | Time Average 20 s reached a new constant in 20 to 21 s. Mix sensor function 0 = **Average**. | Ported; same results. |

Install, configuration and removal of the plugin are in its README. A plugin that fails to load stops all of Fan
Control's hardware from initialising, so remove it once the recording is done.

## Hardware-free curve comparison

Run `cargo test -p fanctl-engine replay_v288 -- --nocapture`. Each CSV row advances the engine once.
The test compares the output on the same row, without shifting either series to hide response lag.
It excludes only blank reference outputs. The timestamps are irregular; controller intervals are set to one
second. The V288 test export specifies one second in both directions for Trigger and two seconds for Auto. This is agreement on one recorded workload, not a calibration or live hardware result.

| Curve | Within 5 percentage points | Median absolute error | Worst absolute error |
|---|---:|---:|---:|
| Linear | 1625/1673 | 0 | 70 |
| Flat | 1672/1693 | 0 | 63 |
| Trigger | 1643/1673 | 0 | 70 |
| Auto | 1365/1673 | 0 | 80 |
| Max of Linear and Trigger | 1648/1673 | 0 | 70 |
| Legacy Auto with the same points | 870/1673 | 3.48 | 80 |

Flat differs for 21 samples because its input is protected through dropout and recovery.
The two Auto controllers interpret their points differently. The new one follows the idle/load
description in [Fan Control's documentation](https://getfancontrol.com/docs/), not an unpublished
transfer function. Neither worst-case error nor a single trace establishes that the controller
is better for a particular cooling system.

CoolerControl [MixFold at 0d73fb9](https://gitlab.com/coolercontrol/coolercontrol/-/blob/0d73fb93b03091b9d83da941d0f299a7a9150182/coolercontrold/daemon/src/engine/commanders/mix.rs)
defines integer averaging, clamped sum and ordered subtraction. The [custom sensor implementation](https://gitlab.com/coolercontrol/coolercontrol/-/blob/0d73fb93b03091b9d83da941d0f299a7a9150182/coolercontrold/daemon/src/repositories/custom_sensors_repo.rs)
applies scale before offset and reads integer millidegrees for file temperatures. mdfan uses the Fan
Control Celsius convention, fixed slots and a freshness limit. It does not import arbitrary paths.

## V288 full profile: 27 virtual outputs

[Sanitized test settings](data/fancontrol-v288-full.json) · [Program trace](data/fancontrol-v288-full.csv)
· [Recorder](../tools/fancontrol-parity-plugin/ParityRig.cs). These are test fixtures, not a loadable hardware profile.
The trace keeps elapsed time, both scripted inputs, outputs and actual Set counters. It removes wall time
and excludes the idle tail after 1,673 s. The next sample after 1,672.488 s was at 1673.489 s.
There are 1,670 rows and 44,759 Set calls. Startup took 3.340 s between the first two samples;
no subsequent interval during the program exceeded 1.018 s. A was blank on 20 rows
(1,503.368–1,522.378 s); B stayed valid. A missing Set is not a zero-duty command.

### What the export numbers mean

| ID | Percentage curve mix | Temperature sensor mix |
|---|---|---|
| 0 | Maximum | Average |
| 1 | Sum | Maximum |
| 2 | Average | Minimum |
| 3 | Minimum | Sum |
| 4 | Subtract | Subtract |

To identify operations, compare each recorded curve mix with the same row's recorded members
(Linear and Trigger for 0; Linear and Flat for 1–4). All five fit 1,649/1,649 complete rows each
within 0.011 points. The nested maximum also fits. Sensor mixes feed 0–100 identity graphs;
each fits 1,648/1,648 complete pairs against A and B **two rows earlier**, with the same tolerance.
These are effective outputs: saturation at 100 does not establish an internal temperature ceiling.
Subtract behaves as first minus second with negative outputs floored at zero, not absolute difference.
Ordered subtraction with more than two operands follows CoolerControl MixFold, not a measured V288 result.

- Sync, Sync −8 points and Sync ×1.20 fit the previous Graph output (clipped to 100) on all 1,648
  comparable rows each. Offset +5 °C and ×0.85 fit A two rows earlier on all 1,648 pairs.
  The file graph agreed within 0.05 points with A two rows earlier (one-decimal file).
  The lag includes recorder sequencing; mdfan does not add an artificial delay.
- Direct Graph matched piecewise interpolation of the previous row's A within 0.031 points on
  1,649 pairs. Time Average matched a 20-sample rolling mean ending two rows earlier within
  0.008 points on all 1,610 complete windows. The nested average matched the mean of recorded
  Time Average, Offset and B from two rows earlier (only B shifted) within 0.008 on 1,648 rows.
- A first reached 70 °C at 150.475 s on the ramp. Trigger switched at 151.476 s and the separate
  2/6 s Trigger at 152.476 s. On the drop to 50 °C at 250.535 s they fell at 251.535 and 256.538 s.
  Keep sustained, cancelable crossings. Graph moved at most +4/−2 points per adjacent populated row;
  the floor test stayed at or above 45% and moved at most +3/−1. Keep the directional limits and
  the independent per-header minimum.
- At 1,513 s, Flat and curve mixes 1–3 still received 37%, and sensor mixes 0–3 followed B.
  Mix 4 stopped receiving commands in both families. Keep mdfan's full-duty protection for all
  affected demands, including Flat, negative offsets and minimums, after the raw source grace.
  A missing file slot fails immediately and a fresh value is usable immediately. A zero Set count
  alone does not tell us what a physical fan would do.
- In the ±1 then ±3 °C noise windows (420–500 s), Smoothed Graph made zero changes in both
  implementations versus 40 each for Direct. Use Smoothed for noise rejection, Direct for fast
  response. Preserve Linear's endpoint holds and Flat's fixed setpoint subject to safety overrides.
- Auto used to change 40 times here. With the bounded hold below load it changed 20 times
  versus V288's 19, and same-row agreement improved from 1,329 to 1,359 of 1,649. On 482 rows
  at A ≥75 °C it stayed more than five points below V288 on three rows both before and after.
  It requests maximum immediately on the 50→80 °C step; V288 reached maximum one row later.
  Keep the exported two-second setting and mdfan feedback. This is not a closed-loop temperature,
  RPM, overshoot or acoustic measurement.
- Keep CoolerControl's integer curve average (20 and 37 yield 28 rather than V288's 28.5),
  capped sum and ordered difference. Preserve fractional sensor averages, separate Delta from
  Subtract, and use V288's Celsius file units with mdfan's slot and freshness restrictions.
  CoolerControl's [function processors](https://gitlab.com/coolercontrol/coolercontrol/-/blob/0d73fb93b03091b9d83da941d0f299a7a9150182/coolercontrold/daemon/src/engine/processors/functions.rs)
  provide the graph response reference; its sensor scale/offset and MixFold sources are linked above.
  This comparison reads published source, not a live CoolerControl run.

### Same-row engine replay

Run `cargo test -p fanctl-engine replay_v288_full_profile -- --nocapture`. The test maps virtual
IDs to synthetic input and control slots in memory. It imports Graph and Linear with their own
rates and reuses a third slot for each other output. File input is reconstructed from A to one
decimal, not read from disk. It scores actual Set rows without lag correction. 42,411/44,759
were within five duty points. Shared inputs mean these are not independent trials.
The worst errors include transition timing and deliberate safety overrides. Neither a good fit
nor a small median proves identical runtime behavior.

| Output | Sets | Within ±5 points | Median absolute error | Worst absolute error |
|---|---:|---:|---:|---:|
| graph | 1649 | 1503 (91.1%) | 0.15 | 65.00 |
| linear | 1649 | 1601 (97.1%) | 0.00 | 70.00 |
| flat | 1669 | 1648 (98.7%) | 0.00 | 63.00 |
| trigger | 1649 | 1619 (98.2%) | 0.00 | 70.00 |
| auto | 1649 | 1359 (82.4%) | 0.00 | 80.00 |
| mixcurve | 1649 | 1624 (98.5%) | 0.00 | 70.00 |
| sync | 1648 | 1460 (88.6%) | 0.16 | 65.00 |
| offset | 1649 | 1558 (94.5%) | 0.02 | 40.00 |
| file | 1649 | 1557 (94.4%) | 0.00 | 40.00 |
| timeavg | 1668 | 1646 (98.7%) | 0.76 | 30.00 |
| mixsensor | 1669 | 1597 (95.7%) | 0.52 | 46.06 |
| mixcurve1 | 1669 | 1605 (96.2%) | 0.00 | 63.00 |
| mixsensor1 | 1669 | 1562 (93.6%) | 0.67 | 46.06 |
| mixcurve2 | 1669 | 1602 (96.0%) | 0.50 | 63.00 |
| mixsensor2 | 1669 | 1620 (97.1%) | 0.56 | 46.56 |
| mixcurve3 | 1669 | 1628 (97.5%) | 0.00 | 63.00 |
| mixsensor3 | 1669 | 1603 (96.0%) | 0.00 | 46.06 |
| mixcurve4 | 1649 | 1602 (97.1%) | 0.00 | 63.00 |
| mixsensor4 | 1649 | 1563 (94.8%) | 0.40 | 83.44 |
| nested | 1669 | 1504 (90.1%) | 0.00 | 63.00 |
| syncminus | 1648 | 1460 (88.6%) | 0.16 | 73.00 |
| syncrel | 1648 | 1426 (86.5%) | 0.00 | 58.00 |
| trigdual | 1649 | 1614 (97.9%) | 0.00 | 70.00 |
| floor | 1669 | 1669 (100.0%) | 0.00 | 3.55 |
| direct | 1649 | 1624 (98.5%) | 0.00 | 65.00 |
| offsetrel | 1649 | 1558 (94.5%) | 0.50 | 40.50 |
| nestedavg | 1669 | 1599 (95.8%) | 0.67 | 46.06 |
