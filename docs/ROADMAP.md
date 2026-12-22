# Roadmap

Open work only. Remove an item when it ships and describe it in [CHANGELOG.md](../CHANGELOG.md).
Sizes are S, M or L. IDs stay the same when the order changes.

## Next: AI tuning fixes

| ID | Fix | Done when | Size |
|---|---|---|---|
| F1 | Repeat runs must match the source run. | Each round stores its options, and the prompt includes the cooldown. A repeat with different loads or timing is caught before any result is cleared, with a choice to use the previous run's options. | M |
| F2 | Keep the PC awake during a suite. | A system-required power request is held while recording and released on finish, cancel, error and window close. | S |
| F3 | Tolerate brief missing readings. | Gaps up to about 3 s in CPU, GPU, derived sensor or RPM readings drop the sample. A longer gap still stops the suite, and so do stalls and engine restarts. | M |
| F4 | A stop limit ends one load, not the suite. | The load shows "Stopped at your limit" and the suite cools down and continues. Reaching a limit during idle stops the suite. | S |
| F5 | Keep finished results until a new run completes. | Cancel or an error restores the previous round. | S |
| F6 | One bad `[tuning]` value must not reset other window preferences. | An out-of-range or mistyped value resets only that table. | S |
| F7 | Close the test gaps. | Tests check the worker time limit, every sensor kind in the 100 °C check, and a repeat with different timing. | S |
| F11 | Let the AI raise duty at 75 °C and above. | Those points accept increases within the usual step, never reductions. Prompt and validator share the rule, and the every-duty test covers it. Pump, dual-purpose and 100% points stay locked. | S |
| F12 | Ignore stop thresholds that cannot trigger. | A header whose minimum duty is above its stop threshold no longer locks its whole curve. A threshold that can stop the fan still does. | S |
| F13 | Say when a goal is not possible. | Before the prompt is copied, the window says when no point can be lowered or raised, and why. The prompt says the same. | S |

## Next: engine fixes

| ID | Fix | Done when | Size |
|---|---|---|---|
| F8 | Stop NVIDIA fans surging around 75 °C. | The 100% override has a release margin, such as holding until 70 °C. Update [NVIDIA.md](NVIDIA.md). Needs a hardware check. | S |
| F9 | Show whole GPU worker errors. | The reload flag no longer overwrites error text, which is now cut to four bytes. A test covers error replies. | S |
| F10 | Make Resume work while recovery is pending. | The engine leaves the user pause and takes control once recovery is confirmed. It logs "resumed" only after taking control. | S |

## Then: quality of life

| ID | Improvement | Size |
|---|---|---|
| Q1 | Ask before Esc, Back, another page or closing the window ends a running suite. | S |
| Q2 | Show overall progress and time left, and notify when the suite finishes. | S |
| Q3 | Accept the AI's whole reply and extract its single JSON block. Refuse a reply with more than one. | S |
| Q4 | Show missing tools before the run, such as "Blender not found: GPU render will be skipped". | S |
| Q5 | Add Quick, Standard and Thorough presets above the timing controls. | S |
| Q6 | Name the affected fans in each proposal. | S |
| Q7 | Replace the click-to-cycle noise button with visible Quiet, Audible and Loud choices. | S |
| Q8 | Label an unset stop limit "Off (hardware protection only)" and make turning it on obvious. | S |
| Q9 | Repeat + and − while they are held. | S |
| Q10 | In Configurations, mark the active entry and explain why Switch or Delete is disabled. | S |
| Q11 | Add **Save and switch**, then **Run same test**, to the preview. Builds on F1. | M |
| Q12 | Show previous and current results with the difference in one table. Builds on F1. | M |
| Q13 | Add **Retry this load** and **Continue suite** after a skip or failure. Builds on F1 and F5. | M |
| Q14 | Keep finished measurements after the window closes, with a clear button. Builds on F1. | M |
| Q15 | Give the Curves graph more height at minimum window size by collapsing Response. | M |

## Later: features

In the preferred order:

1. Automatic fan calibration: minimum sustainable speed, starting duty, maximum RPM and the duty-to-RPM relationship. Exclude pumps from stop tests. Needs supervised hardware checks.
2. RPM-based curves.
3. Weighted sensor averages, such as CPU 30% and GPU 70%.
4. Graph-based offsets that vary with speed.
5. Curve simulator that replays recorded temperatures before applying a change.
6. Cooling diagnostics that explain why a fan runs at its current speed.

Not ordered yet:

- Alerts for temperature, low RPM, pump failure and sustained abnormal readings
- Temporary manual fan adjustment
- Automatic stall recovery: a controlled restart, then escalation
- Noise avoidance zones that skip resonant RPM ranges
- Behavior comparison between two configurations
- Quiet, Balanced and Performance generation from fan roles, without an AI
- Configuration switching by Windows power mode, hotkey or command line
- More temperature sources: GPU hotspot, VRAM, VRM, SSD and coolant where supported
- Custom dashboards for arranging and comparing live graphs

## Waiting

- PWM/DC reporting (#27) and stopping PWM fans through DC mode: no documented way to detect or switch the mode at runtime on either supported board.
- Tracked issues: #9 release signature, #17 named object security, #18 limited token at startup.

## Hardware checks still open

- An AI tuning proposal saved, switched to and compared with a repeat run
- Restarting a fan from 0 RPM
- NVIDIA recovery after its worker is killed, and sleep/wake with manual GPU control
- Upgrade to 0.4.0 and uninstall

## Sources

[Fan Control](https://getfancontrol.com/docs/) ·
CoolerControl [calibration](https://docs.coolercontrol.org/cooling/calibration.html),
[overlays](https://docs.coolercontrol.org/cooling/overlay-profiles.html),
[custom sensors](https://docs.coolercontrol.org/monitoring/custom-sensors.html) and
[alerts](https://docs.coolercontrol.org/monitoring/alerts.html)
