# Roadmap

Open work only. Remove an item when it ships and describe it in [CHANGELOG.md](../CHANGELOG.md).
Sizes are S, M or L. IDs stay the same when the order changes.

## Now: tuning rework

AI tuning recorded what the current curves do and asked an AI for small point changes. It never changed a fan speed, so nothing showed how temperature answers to fan speed. The rework measures that directly. Each phase is one pull request and needs a check on hardware.

| ID | Phase | Size | State |
|---|---|---|---|
| T1 | **Engine hold.** The engine holds a header at a fixed duty in place of its curve, for a short lease the sender renews. It ends by itself when the lease runs out, on pause, Fan Control, sleep and exit, when a temperature reading is lost and at 100 °C. The pump minimum stays. A fan the hold may have stopped restarts at full duty. See [Holding a fan](USING-MDFAN.md#holding-a-fan). | M | Built and unit-tested, not run on hardware |
| T2 | **Calibration.** Per fan: starting duty, lowest steady duty, top RPM and the duty-to-RPM relationship, measured with holds and stored per header. Pumps are never stopped. See [Measuring fans](USING-MDFAN.md#measuring-fans). | L | Built and unit-tested, not run on hardware |
| T3 | **Cooling map.** Under each load, step the fans down with holds and record where temperatures settle: which fans cool the CPU or the GPU, and where more speed stops helping. | L | Open |
| T4 | **Generator.** Silent, Balanced and Cool built from the map without an AI. It may choose curve types and sources, not only move points. It replaces the prompt, the reply preview and the limit of four changes of five points. AI tuning returns to the window with this phase. | L | Open |
| T5 | **Agent tools.** Commands that answer in JSON: calibrate, measure with holds or a trial configuration, validate. An AI agent can then run the loop itself, within the same limits. | M | Open |

Kept from AI tuning: the load runner, measurement, options, stop limits and the results screen.

Loads for T3, since OCCT offers no way for another program to start a test on its personal editions:

- mdfan's own CPU and GPU loads at fixed levels, as the default. A GPU load that needs no installed program is wanted; whether Direct3D makes that practical is unchecked.
- A Rust build and a Blender render as everyday loads. These shape most of a curve.
- FurMark 2 and Prime95 when installed, for the top of a curve only. FurMark 2 documents its command line; Prime95's is unconfirmed.
- Recording while the user runs a load of their own, such as a game.

## Then: quality of life

| ID | Improvement | Size |
|---|---|---|
| Q11 | Add **Save and switch**, then **Run same test**, to the preview. | M |
| Q12 | Show previous and current results with the difference in one table. | M |
| Q13 | Add **Retry this load** and **Continue suite** after a skip or failure. | M |
| Q14 | Keep finished measurements after the window closes, with a clear button. | M |
| Q15 | Give the Curves graph more height at minimum window size by collapsing Response. | M |

## Later: features

In the preferred order:

1. RPM-based curves. Needs T2.
2. Weighted sensor averages, such as CPU 30% and GPU 70%.
3. Graph-based offsets that vary with speed.
4. Curve simulator that replays recorded temperatures before applying a change.
5. Cooling diagnostics that explain why a fan runs at its current speed.

Not ordered yet:

- Alerts for temperature, low RPM, pump failure and sustained abnormal readings
- Temporary manual fan adjustment in the window, on the engine hold of T1
- Automatic stall recovery: a controlled restart, then escalation
- Noise avoidance zones that skip resonant RPM ranges
- Behavior comparison between two configurations
- Configuration switching by Windows power mode, hotkey or command line
- More temperature sources: GPU hotspot, VRAM, VRM, SSD and coolant where supported
- Custom dashboards for arranging and comparing live graphs

## Waiting

- AI tuning stays hidden until T4. To show the current version, set `SHOW_AI_TUNING` in `crates/fanctl/src/app/configurations.rs`, restore its README paragraph and changelog entries from commit `7fd7fd2`, drop the "Hide AI tuning" changelog line if it is unreleased, remove the note in USING-MDFAN.md and render the screenshots. Q11 to Q14 are decided again with T4, which replaces the preview they build on.
- PWM/DC reporting (#27) and stopping PWM fans through DC mode: no documented way to detect or switch the mode at runtime on either supported board.
- Tracked issues: #9 release signature, #17 named object security, #18 limited token at startup.

## Hardware checks still open

- T1: `fanctl-poc hold` on a case fan and on the pump header, ending by Ctrl+C, by closing its terminal and by Pause; a fan held at 0% restarting when the hold ends
- T2: **Measure** on a case fan that stops, on one that turns at 0% and on the pump; **Stop** and closing the window part-way; whether a real fan's speed settles within the run's limits; **Use measured**, then Apply, and the fan starting and stopping at those duties
- An AI tuning proposal saved, switched to and compared with a repeat run
- A full AI tuning suite with sleep enabled, a stop limit reached under load and a brief GPU reading gap
- Restarting a fan from 0 RPM
- NVIDIA fans at full speed from 75 °C, holding until the card cools to 70 °C
- NVIDIA recovery after its worker is killed, and sleep/wake with manual GPU control
- Upgrade to 0.4.0 and uninstall

## Sources

[Fan Control](https://getfancontrol.com/docs/) ·
CoolerControl [calibration](https://docs.coolercontrol.org/cooling/calibration.html),
[overlays](https://docs.coolercontrol.org/cooling/overlay-profiles.html),
[custom sensors](https://docs.coolercontrol.org/monitoring/custom-sensors.html) and
[alerts](https://docs.coolercontrol.org/monitoring/alerts.html) ·
[FurMark 2 command line](https://www.geeks3d.com/furmark/command-line/) ·
OCCT [editions](https://www.ocbase.com/purchase-pro)
