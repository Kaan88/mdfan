# Fan Control parity plugin

A Fan Control plugin that records how each of Fan Control's curve and sensor types responds to a known temperature
program, **without touching real fans**. It uses only Fan Control's public plugin API (`FanControl.Plugins.dll`, the
interfaces `IPlugin2`, `IPluginSensor` and `IPluginControlSensor`).

What it adds to Fan Control:

- two temperature sensors, **Parity Temp A** (a scripted 28-minute program: settle, a slow rise, sudden steps,
  ±1 °C and ±3 °C noise, a ramp up and down through thresholds, a 3 s spike, eight 15 s bursts, a slow 30-95 °C swing,
  20 s with the sensor missing, a final settle) and **Parity Temp B** (50 ± 15 °C, period 180 s);
- the original eleven virtual controls, **Parity Graph**, **Parity Linear**, **Parity Flat**, **Parity Trigger**, **Parity Auto**,
  **Parity Mix curve**, **Parity Sync**, **Parity Offset sensor**, **Parity File sensor**, **Parity TimeAvg sensor**,
  **Parity Mix sensor**: assign one test curve to each;
- sixteen additional outputs for the extended run (see below); the original CSV columns stay in place;
- `%LOCALAPPDATA%\mdfan-parity\temp_a.sensor`, Temp A's value, for a File sensor to read.

It writes `%LOCALAPPDATA%\mdfan-parity\parity-<date-time>.csv`: per Fan Control update, the time, both temperatures,
and for each control the last percentage Fan Control set and how many times it set it since the previous row.

## Build and install

```
dotnet build -c Release -p:FanControlDir="<folder with FanControl.exe>"
```

With Fan Control closed, copy **both** `FanControl.MdfanParity.dll` and `FanControl.Plugins.dll` from
`bin\Release\net48\` into `<Fan Control>\Plugins\MdfanParity\`. Fan Control loads each plugin in isolation from its
own folder. The plugin targets .NET Framework 4.8 and ships the API copy from Fan Control's own HWInfo plugin, the
layout known to load. Two earlier builds (.NET 10, with and without the API copy) failed to load, and a plugin that
fails to load stops **all** of Fan Control's hardware from initialising, leaving the fans uncontrolled: if Fan Control
reports missing sensors after installing it, exit Fan Control and delete the folder. Remove that folder to uninstall.

## Test setup

Use a copy of your normal configuration, so your real fans keep their curves, and add (sensor types on the identity
curve, `0 °C → 0 %` to `100 °C → 100 %`, so the control's percentage equals the sensor's value):

| Control | Curve |
|---|---|
| Parity Graph | Graph on Temp A, with your usual hysteresis and response times and step limits |
| Parity Linear | Linear on Temp A |
| Parity Flat | Flat |
| Parity Trigger | Trigger on Temp A |
| Parity Auto | Auto on Temp A |
| Parity Mix curve | Mix of two of the curves above |
| Parity Sync | Sync to Parity Graph |
| Parity Offset sensor | identity curve on an Offset sensor of Temp A |
| Parity File sensor | identity curve on a File sensor reading `temp_a.sensor` |
| Parity TimeAvg sensor | identity curve on a Time Average sensor of Temp A |
| Parity Mix sensor | identity curve on a Mix sensor of Temp A and Temp B |

Set the step limits of the controls on identity curves to 100 %/s, so they show the sensor itself. Start Fan Control,
leave it for the program's length, then exit it. The newest CSV is the recording.

## Extended run

Use a separate configuration with only the plugin controls enabled. Assign **Curve mix 1–4** to
Linear and Flat and **Sensor mix 1–4** to A and B through identity graphs. The suffix is the
exported function number, not a claim about its meaning. Check each result against the two
inputs, including points where their ordering changes. Use **Nested maximum** for the maximum
of the original curve mix, Flat and Auto, and **Nested average** for the average of the time
average, absolute offset and B.

The remaining outputs compare Sync −8 points and +20% relative to Graph, a Trigger with 2 s
up and 6 s down, Linear on B with a 45% floor and +3/−1 points per second, Graph with zero
hysteresis and delay, and an identity graph on A with a −15% proportional offset.

Load the configuration and restart Fan Control with it selected to record the complete program
from the first update. Check for 27 virtual controls. Each control adds a value column and a
`sets_` count; a blank output is not a measured zero. These plugin identifiers are for recording,
not motherboard inputs for the mdfan importer.
