# Roadmap

Open work only. Remove an item when it ships and describe it in [CHANGELOG.md](../CHANGELOG.md).
Sizes are S, M or L. IDs stay the same when the order changes.

## Now: tuning rework

mdfan measures how temperatures answer to fan speed and builds configurations from that. All five phases are in 0.6.0, built and unit-tested. None has run on hardware yet: see the [checks below](#hardware-checks-still-open).

| ID | Phase | Guide |
|---|---|---|
| T1 | **Engine hold** | [Holding a fan](USING-MDFAN.md#holding-a-fan) |
| T2 | **Calibration** | [Measuring fans](USING-MDFAN.md#measuring-fans) |
| T3 | **Cooling map** | [Tune fans](USING-MDFAN.md#tune-fans) |
| T4 | **Generator** and the Tune fans page | [Tune fans](USING-MDFAN.md#tune-fans) |
| T5 | **Agent tools** | [Commands](USING-MDFAN.md#commands-for-scripts-and-ai-agents) |

Left out so far:

- A trial configuration for scripts: run one for a limited time without switching to it. It needs an engine change.
- A GPU load that needs no installed program. Whether Direct3D makes that practical is unchecked.
- FurMark 2 and Prime95 as loads when installed, for the top of a curve only. FurMark 2 documents its command line; Prime95's is unconfirmed. OCCT offers no way for another program to start a test on its personal editions. All three work with `fanctl-poc map` when you start them yourself.
- A shorter run. Five separate fans take about an hour for each load.

## Then: quality of life

| ID | Improvement | Size |
|---|---|---|
| Q11 | Add **Save and switch** to the results of Tune fans. | S |
| Q12 | Run the loads of a saved result again and show expected and measured temperatures side by side. | M |
| Q13 | Add **Retry this load** to Tune fans after a failure. | S |
| Q15 | Give the Curves graph more height at minimum window size by collapsing Response. | M |
| Q16 | Show a measured fan's age and what **Use measured** will change before it changes it, and let the user discard a measurement, for example after swapping a fan. | M |
| Q17 | Show **Stop** for a running measurement on every page, and ask before **Apply** ends one, as Tune fans does. | S |
| Q18 | Show the reason of each failed fan in its row after **Measure all**, not only the last one. | S |
| Q19 | Ask before a load that was too hot for any slower speed replaces an earlier full result of the same load. | S |
| Q20 | Give a fan its **Start** when a Graph curve with a minimum step above 1 and threshold hopping off keeps it just above **Stop** while the curve asks for less. It can stand still at that duty after a pause. | S |
| Q21 | Keep 30 seconds between two Starts given again also when a stalled fan turns for a moment while the first one waits for its curve. | S |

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

- PWM/DC reporting (#27) and stopping PWM fans through DC mode: no documented way to detect or switch the mode at runtime on either supported board.
- Tracked issues: #9 release signature, #17 named object security, #18 limited token at startup.

## Hardware checks still open

- T1: `fanctl-poc hold` on a case fan and on the pump header, ending by Ctrl+C, by closing its terminal and by Pause; a fan held at 0% restarting when the hold ends
- T2: **Measure** on a case fan that stops, on one that turns at 0% and on the pump; **Stop** and closing the window part-way; whether a real fan's speed settles within the run's limits; **Use measured**, then Apply, and the fan starting and stopping at those duties
- T3 and T4: **Tune fans** with one load and then all four: whether temperatures settle within a step, the time against the estimate, **Stop** and closing the window part-way, the load ending with them, and sleep staying off. Then a saved Silent, Balanced and Cool under the same load against their expected temperatures
- T5: `fanctl-poc map` with a load of your own, then `presets --save`
- The held fans at full speed after 100 °C, until it is below 90 °C
- Restarting a fan from 0 RPM
- A case fan with a Start duty and a curve below its stopping point getting its Start again, at most every 30 seconds
- NVIDIA fans at full speed from 75 °C, holding until the card cools to 70 °C
- NVIDIA recovery after its worker is killed, and sleep/wake with manual GPU control
- Upgrade from 0.5.0 and uninstall

## Sources

[Fan Control](https://getfancontrol.com/docs/) ·
CoolerControl [calibration](https://docs.coolercontrol.org/cooling/calibration.html),
[overlays](https://docs.coolercontrol.org/cooling/overlay-profiles.html),
[custom sensors](https://docs.coolercontrol.org/monitoring/custom-sensors.html) and
[alerts](https://docs.coolercontrol.org/monitoring/alerts.html) ·
[FurMark 2 command line](https://www.geeks3d.com/furmark/command-line/) ·
OCCT [editions](https://www.ocbase.com/purchase-pro)
