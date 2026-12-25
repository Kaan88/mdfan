# Engine configuration reference

One UTF-8 TOML document describes sensors, profiles and fan assignments. Put it in `%APPDATA%\mdfan\configs\<name>.toml`. Select its name in Configurations or in the engine tray. The [complete example](config.example.toml) is the MSI default. The defaults below apply when **individual TOML keys are omitted**. A complete document includes its channel list. To release all assigned motherboard headers, remove `fan_layout` and the `[[channel]]` tables and put `channel = []` before the first table. Remove `nvidia_profile` too if you want the driver to control GPU fans.

## Top level

| Key | Type and default | Meaning |
|---|---|---|
| `poll_interval_ms` | Integer, 1000 | Normal engine poll period, 500–5000 ms inclusive |
| `nvidia_profile` | String, omitted | Experimental [GPU 0 fan control](NVIDIA.md) using a direct GPU core profile |
| `[[tray_sensor]]` | Array of tables, empty | Pinned temperature readings and colors |
| `[[fan_layout]]` | Array of tables, empty | Header order and shared profile groups |
| `[[sensor]]` | Array of tables, empty | Derived sensors, evaluated in order |
| `[[profile]]` | Array of tables, empty | Named curves and response functions |
| `[[channel]]` | Required array of tables | Assignments by zero-based chip channel index. Omitted physical headers use BIOS control |

Sensor, profile and channel names must contain a non-whitespace character and fit in 31 UTF-8 bytes. References use exact, case-sensitive names. Sensor names must be unique among all sensors and built-ins. Profile names must be unique among profiles. Channel indices must be unique. Duplicate channel display names pass validation.

## Sensors

Each table requires `name` and `kind`. Enter the fields for the chosen kind.

| `kind` | Required keys | Values |
|---|---|---|
| `offset` | `source`, `degrees` | Signed correction from −100 to 100 °C (or percent with `proportional = true`); a critical source stays critical |
| `file` | `slot` | Integer 1–16; see [file sensors](USING-MDFAN.md#file-sensors) |
| `time_average` | `source`, `time_window_seconds` | One source name and a window of 1–300 seconds |
| `exponential_moving_avg` | `source`, `time_window_seconds` | Same inputs, with exponential weighting |
| `mix` | `sources`, `mix_function` | Nonempty array of source names. Function is `min`, `max`, `delta`, `avg`, `sum` or `subtract` |

A source may be `cpu_package`, `gpu_core` or an earlier derived sensor. This rules out forward references and cycles. Profiles can use any declared sensor. Files are limited to 1 MiB, 128 sensors, 128 profiles, 16 channel tables, 128 inputs per mix and 512 points per curve. A file over the sensor, profile or channel count gets that single error and no further checks. Selectors are limited to 256 bytes. Validation stops checking a sensor or profile once its name or its input or point list exceeds the limit, quotes at most 31 bytes of a name in a message, and reports at most 32 problems and 4 KiB of text, followed by a count of the rest. Live status carries the first 16 custom sensors and history carries the first 30. Extra sensors still participate in control.

## Temperature tray icons

Add one table per temperature. A source can be `cpu_package`, `gpu_core` or a
derived sensor name. Use a unique source and a six-digit RGB color. For example,

```toml
[[tray_sensor]]
source = "cpu_package"
color = "#F6A748"

[[tray_sensor]]
source = "gpu_core"
color = "#57CDE3"
```

Omit the tables for no extra icons. The window's **Sensors → Tray icons**
menu edits these entries. Unavailable readings show a dash.

## Profiles and functions

Use `curve = { kind = "flat" }` with one point (only duty matters). For `linear`, `trigger`, `auto_load` or legacy `auto`, provide two increasing temperatures below 100 °C with nondecreasing duties. Only Graph and Linear support Smoothed response. Other types accept a default function or imported direct rates with both minimum steps set to one and positive maximum steps.

- `curve = { kind = "trigger", response = 1, response_down = 3 }`: require a sustained crossing for 0–60 seconds. `response` defaults to immediate; `response_down` defaults to `response`.
- `curve = { kind = "auto_load", step = 2, deadband = 3, response = 1 }`: idle and load points. Step is 1–100 percentage points, deadband 0–50 °C and less than the temperature span, response 0–60 seconds. All three are integers. Existing `kind = "auto"` retains the legacy target/upper-limit controller.

Sync and Mix take earlier curves by exact name. Set `sensor = ""` and `speed_profile = []` for both. Examples:

- `curve = { kind = "sync", source = "Intake", offset = -5 }` (integer percentage points, −100 to 100; add `proportional = true` for a relative percentage).
- `curve = { kind = "mix", first = "Processor", second = "Graphics", operation = "max" }` (distinct inputs; optionally add `extra = ["Intake"]`; operations: `min`, `max`, `average`, `sum`, `subtract`).

See [curve behavior](PROFILES.md#curve-types) for the meaning of each parameter.

| Key in `[[profile]]` | Required | Meaning |
|---|---|---|
| `name` | Yes | Profile name used by channel assignments |
| `curve` | No | Inline table with `kind`; omitted means `graph` |
| `sensor` | Yes | One built-in or derived sensor name; `""` for Sync and Mix |
| `speed_profile` | Yes | Array of `[temperature, duty]` pairs; empty only for Sync and Mix. Temperatures must be finite, strictly increasing and in 0–150 °C. Duty is an integer from 0 to 100 |
| `function` | No | Nested response table. Omission uses the defaults below |

For Graph, a single point is valid. The runtime normalizes the curve to nondecreasing duty and inserts 100 °C / 100%, including when the file specifies less duty at 100 °C. For interpolation, timing and worked examples see [How profiles work](PROFILES.md).

| Key in `[profile.function]` | Default | Meaning and allowed range |
|---|---|---|
| `step_size_min` | 2 | Skip smaller upward duty differences, 1–100 percentage points |
| `step_size_max` | 100 | Maximum rise per tick, 0–100. A positive maximum must cover its directional minimum. Zero sets the maximum equal to the minimum |
| `step_size_min_decreasing` | 0 | Downward minimum, 0–100. Zero reuses both upward sizes |
| `step_size_max_decreasing` | 0 | Downward maximum per tick, 0–100. With a separate downward minimum, zero sets the maximum equal to that minimum |
| `threshold_hopping` | true | Allows the inactivity latch to cross the temperature band and minimum duty difference |
| `bypass_min_at_extremes` | false | Allows a sub-minimum duty change to a target of exactly 0% or 100%. The maximum still applies |
| `kind` | Identity | Nested table described below |

Validation rejects a directional minimum above a positive maximum. A zero maximum selects a fixed step. Put the kind discriminator in its own table.

```toml
[profile.function.kind]
f_type = "standard"
deviance = 2.0
response_delay = 3
only_downward = false
deviance_decreasing = 4.0
response_delay_decreasing = 8
ignore_hysteresis_at_limits = true
```

| Key in `[profile.function.kind]` | Default or requirement | Meaning |
|---|---|---|
| `f_type` | Required when the table is present | `identity` (Direct) or `standard` (Smoothed) |
| `deviance` | Supply for Standard | Upward temperature band in °C, 0–20 |
| `response_delay` | Supply for Standard | Upward delay in seconds, integer 0–255 |
| `only_downward` | Supply for Standard | Boolean. When true, a rise bypasses temperature filtering. A fall that would lower the current duty still has to satisfy the downward window |
| `deviance_decreasing` | Inherits `deviance` | Downward band in °C, 0–20 |
| `response_delay_decreasing` | Inherits `response_delay` | Downward delay in seconds, integer 0–255 |
| `ignore_hysteresis_at_limits` | false | Bypass the temperature band after a sustained rise to the configured top end or fall to the bottom end |

**Supply all three of `deviance`, `response_delay` and `only_downward` for Standard.** Validation names the profile and each missing setting. A rejected reload preserves the running configuration. With Identity, omit the Standard fields. Top-level, profile, function and channel tables reject unknown keys. The sensor and function-kind variant fields lack that strict unknown-key check.

## Fan order and group profiles

**Fans → Organize** saves the order in `fan_layout`. Each named group owns
one profile assignment. Omit the group profile for BIOS control. Members
omit their individual `profile` and retain their own tachometer, minimum
duty and start/stop settings. Removing a member copies the current group
assignment to it. Pump headers stay independent.

Group names must be unique ignoring case and surrounding spaces, with
1–31 bytes of text. The menu reserves `Independent` and `New group`.
Each group gets an unused palette color on creation or when loading an
older layout. The optional `color` uses `#RRGGBB` and stays with the group
when it moves.

```toml
[[fan_layout]]
name = "Case fans"
color = "#22B8B0"
members = [2, 3, 4]
profile = "Case"

[[fan_layout]]
members = [0]
```

An unnamed row orders one independent fan. Each physical index may occur
once. Omitted channels follow in hardware order. Older arrays such as
`fan_layout = [[2, 3, 4], [0]]` load with the members' common assignment.

## Channels

| Key in `[[channel]]` | Default or requirement | Meaning |
|---|---|---|
| `index` | Required | Integer 0–15, in chip order. Use a physical index from the [MSI](boards/msi-mpg-z790-carbon-wifi.md) or [Gigabyte](boards/gigabyte-b650-gaming-x-ax-v2.md) header table. Board-aware validation rejects indices beyond the physical headers |
| `name` | Required | Display name |
| `profile` | Omitted | Name of an existing profile. Leave the key out for BIOS control |
| `case_fan` | false | Only for dual-purpose fan/pump headers. Set true only after verifying a case fan is connected. This permits duty below 50% including stop. Dedicated pump headers reject this setting |
| `start_duty` | 0 | Minimum duty when output rises from zero, integer 0–100. Higher requests take effect immediately. Given again, at most every 30 seconds, to a fan that reads 0 RPM for five seconds while driven below it |
| `start_duration_ms` | 0 | Startup duration in milliseconds, integer 0–10000. Zero uses one poll. A nonzero value expires at the first poll on or after the deadline. A new zero output cancels the boost |
| `stop_duty` | 0 | Commands below this percentage request zero before enforcing minimum and pump floors, integer 0–100 |
| `min_duty` | 0 | Minimum commanded duty in percent, integer 0–100. A pump with an assigned profile requires at least 50 |
| `tach` | true | The connected fan supplies a speed signal. Use false for **No tach**. Speed display and stall monitoring also depend on the physical header’s tach capability |

Include at least one `[[channel]]` table or specify `channel = []` at the top level to leave all fans on BIOS control. Empty files and prefixes missing the channel list are refused.

Each board’s generated Default lists every header. CPU headers start on CPU with a 30% floor, pump and dual-purpose headers on Pump with a 60% floor and system headers on BIOS with a zero floor. CPU, Pump and Case all use the 20-second CPU average, asymmetric Smoothed settings shown above, and 4-point rises / 2-point falls per tick with a one-point minimum in both directions.

## Saving and migration

Window and tray writers lock `configurations.lock` during store operations. Saved TOML and the selector use a newly created temporary file, sync and rename. If replacing a configuration that the window initially failed to load, Apply also attempts a sibling backup named `<name>.toml.bad-<pid>-<id>`. Hand edits to an active file should be saved as a complete replacement. For initialization, rejected reloads and file naming see [Using mdfan](USING-MDFAN.md).

The window reloads an externally changed file while the draft is clean. Apply compares the original bytes under the configuration lock. If the file changed, the draft stays open. Revert loads the external version. The footer distinguishes a disk save from the engine acknowledging the saved settings.

## Optional NVIDIA control

Set the top-level `nvidia_profile` to an existing profile name before the first
table. Only profiles reading `gpu_core` directly are accepted, with polls at
500–1000 ms. Omit this key to leave the fans to the driver. See [NVIDIA](NVIDIA.md).
