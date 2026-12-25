# How profiles work

A profile answers three questions. Which temperature matters? What duty should the fan reach at that temperature? How quickly should it get there? Choose the **input sensor**, draw the **curve**, and set the **response** on Curves. Assign the result to one or more headers on Fans. Choose **Apply** to save. A configuration contains all profiles, sensors and assignments together.

![Input, curve points and directional response controls](../crates/fanctl/screenshots/curves-dark.png)

## From temperature to fan duty on a Graph curve

1. Read CPU package and GPU core, then evaluate derived sensors in file order. A profile reads one of those values.
2. **Direct** uses the current input each tick. **Smoothed** first decides which temperature has held long enough to use.
3. Interpolate between curve points and round to the nearest whole percent. Below the first point, use its duty. The engine makes falling duty segments level, adds a 100 °C / 100% point, and never reduces duty farther along the curve.
4. Apply the directional duty step rules. The first computed duty can go straight to its target. Later ticks can move partway, skip a small change or hold.
5. Below the optional Stop threshold, request zero. Clamp the result to the individual fan’s minimum and the board’s pump minimum. When output rises from zero, Start sets a temporary floor for one poll or the configured duration. A higher request takes precedence. Returning to zero ends the boost. At expiry, output follows the current demand even if hysteresis held the temperature steady. Response state belongs to each assigned header. These floors affect the written duty, while the step calculation remembers the duty **before** the floor.

For example, two system fans share a profile with points at 60 °C / 40% and 70 °C / 60%. At an accepted 65 °C the target is 50%. Once the response settles, a fan with a 30% minimum receives 50%, and one with a 55% minimum receives 55%. A header assigned **BIOS control** takes its duty from the motherboard. On the reference board the default CPU minimum is 30%, the configured pump minimum is 60%, and the independent pump safety floor is 50%.

## Speed up, slow down and skip small changes

A Smoothed profile tracks the last temperature it accepted. To speed up normally, every reading in the up window must exceed that temperature **plus** the up threshold. It accepts the **lowest** reading in that window. To slow down, every reading in the down window must fall below the accepted temperature **minus** the down threshold. It accepts the **highest** reading in that window. Equality with the threshold holds the previous target. The first valid reading establishes the initial response, including when it is zero. Changing a sensor source resets every dependent average and profile response.

For example, start at an accepted 60 °C / 40%, with a 2 °C up threshold, 3-second up delay and 4-point up step at the normal one-second poll. Readings of 65, 67 and 66 °C sustain at least 65 °C. On the third sample the curve above targets 50%. The fan advances through 44%, 48%, then 50% if the target holds and the minimum step is one point. A single 67 °C spike surrounded by 60 °C readings does not meet that window. For a fall from an accepted 65 °C with a 4 °C threshold and eight-sample delay, eight readings at 60 °C qualify. A 2-point down limit then takes 50% through 48%, 46%, 44%, 42% and 40%.

**Skip changes smaller than** sets the minimum difference from the last computed duty, in percentage points. With a 3-point minimum, a move from 40% to 42% normally holds. The optional threshold-hopping latch can admit a small sustained change after inactivity (normally about 30–60 seconds’ worth of ticks). TOML can also permit a final sub-minimum step to exactly 0% or 100%. Hops respect the maximum step. Validation rejects a minimum larger than its positive maximum. With hopping disabled the latch can reapply the last accepted temperature.

**Skip the temperature band at the curve’s ends** relaxes the temperature threshold. The directional **delay and duty step limits still apply**. Suppose the last accepted input was 89 °C, the last drawn point is 90 °C / 100%, and the up band is 2 °C. With the option enabled, three readings at 90 °C satisfy a three-sample up delay and qualify for the endpoint even though the rise is only 1 °C. The lower endpoint works in the falling direction. The automatically added 100 °C point does not define this option’s endpoints. A single-point curve has no distinct pair of ends.

Direct skips the temperature threshold and delay. Switching to Direct removes the draft’s step limits. Returning to Smoothed in the same editing session restores the previous response and steps. Direct profiles loaded from TOML honor their configured steps. To follow a curve in one step on each tick, use a one-point minimum change and a 100-point maximum change in each direction.

**Timing.** All duty steps are per engine tick. The window displays percentage points per poll. At a 2,000 ms poll, a 4-point step gives roughly two percentage points per second. Delay windows use the configured duration divided by the poll period, rounded up to at least one sample (up to 510). Sensor windows also count samples. Identify checks the selected header separately and preserves the regular profile cadence.

## Choosing the input

- **CPU package** or **GPU core** responds to the corresponding raw reading.
- **Time average** uses the mean of available samples in its window. At a one-second poll, a 20-second window holds up to 20 readings and starts with those available. For example, ten samples at 50 °C followed by ten at 70 °C give 60 °C.
- **Exponential moving average** recomputes a weighted average over valid samples in the window, oldest first. With a three-sample window the weight of each new sample is ½. Readings of 50, 60 and 70 °C yield 62.5 °C.
- **Mix** combines earlier sensors or raw inputs. For a shared case profile, take the maximum of a CPU average of 62 °C and a GPU average of 74 °C. The curve sees 74 °C. Other choices are minimum, arithmetic mean, sum (clamped to 0–150 °C) delta (maximum minus minimum) and subtract (first minus every later input, clamped to 0–150 °C).

## What happens when a sensor disappears?

The engine remembers the last finite CPU and GPU readings separately. A missing reading uses that source’s last good value for up to **three seconds**, measured from the successful sample. A good reading within the grace period continues the normal response. Poll frequency changes when the engine next checks the source.

On the first poll beyond three seconds, every controlled profile depending on the failed source commands **100% immediately**. A source with no good sample enters this state on its first control tick, including at logon while a GPU driver is starting. The failure propagates through averages, EMA and every mix. A healthy 45 °C input in a minimum mix cannot mask a failed input. Unaffected profiles keep their normal response. Leaving full duty needs fresh readings without a gap for three seconds (at least two polls): a source that reports only now and then keeps its profiles at 100%. After that, normal filtering and downward step limits resume from full duty, and averages restart from the fresh readings.

The [config reference](CONFIG.md) gives field names and defaults. The [Z790 Carbon example](config.example.toml) contains the CPU, Pump and Case profiles supplied on first start.

## Curve types

- **Graph** uses the existing interpolation and response rules above.
- **Linear** interpolates between two points, holding each end duty beyond its temperature. Direct and Smoothed responses are available.
- **Flat** requests one duty while watching a temperature input.
- **Trigger** switches to high duty at or above the upper temperature and low duty at or below the lower temperature. The crossing must persist for the corresponding **Delay up** or **Delay down**; returning inside the band cancels the timer. Between thresholds it holds its previous state, starting high if there is no previous state.
- **Auto** interpolates linearly between idle/minimum and load/maximum below the load zone, which begins at load minus deadband. With a nonzero deadband, readings strictly between idle and the load zone hold the last accepted duty while the temperature stays within 1 °C of the accepted input and the interpolated duty stays within four points. Larger changes and zone crossings bypass this hold. On entry from below it seeds at least the duty at that boundary. Inside the zone a rising temperature or a reading above load increases duty by Step after Response seconds. Cooling at or below load reduces it by half a step after twice the delay. A steady reading at or below load holds duty. A direction change restarts the timer. At load plus the deadband (at least 1 °C above load), it requests the maximum. Duty is bounded by the two configured speeds. Start with a steady workload; this is feedback, not fan calibration.
- **Auto · legacy** is the original temperature feedback. The first reading seeds duty by linear interpolation between target/minimum and upper/maximum. Each poll adds the temperature error in degrees times the poll interval in seconds, limited to a rise of 8 or a fall of 2 percentage points per second. Duty stays within the configured bounds. At the upper temperature it requests the maximum immediately. It does not measure fan RPM to calibrate the limits.
- **Mix** combines two or more earlier outputs by maximum, minimum, average (round down once), sum (cap at 100%) or subtract (first minus all others, floor at zero).
- **Sync** follows one earlier curve. On a 60% source, −10 points gives 50%, while a proportional −10% gives 54%. Results round to whole points and clamp to 0–100%.

Mix and Sync read curve demands after response processing and before header floors. Each destination enforces its own floor. Imported direct step limits for Flat, Trigger, Auto, Mix and Sync apply at the destination. When the curve asks for the Stop threshold or more and the next step would still end below it, the fan goes straight to the requested duty. A Sync follows a named curve, not a physical header reassigned later. Missing inputs after any applicable grace period and readings at or above 100 °C override the new curve types to full duty, including through negative offsets and minimum mixes. NVIDIA control requires a direct GPU temperature input and retains its own temperature override.
