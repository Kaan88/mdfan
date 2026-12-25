# Adding support for a motherboard or CPU

The board owner verifies hardware. A coding agent can inspect sources, implement the port, and
run builds, unit tests, and headless screenshots. Start with [AGENTS.md](../AGENTS.md) and use the
[MSI MPG Z790 Carbon WiFi board page](boards/msi-mpg-z790-carbon-wifi.md) as a template.

## 1. Identify the hardware

Collect the exact firmware strings from Windows. These commands read the registry and can run
without elevation.

```powershell
reg query HKLM\HARDWARE\DESCRIPTION\System\BIOS /v BaseBoardManufacturer
reg query HKLM\HARDWARE\DESCRIPTION\System\BIOS /v BaseBoardProduct
```

Record the Super I/O model and revision from HWiNFO or LibreHardwareMonitor. Use the board manual
and a sensor snapshot to map the chip's channels to physical header names. Record each header's
CPU, pump, or system role. Use the header pinout to record whether it accepts a tach signal.
An empty header or a fan without a speed wire can read 0 RPM on a tach-capable header.
Stall monitoring requires both the board's tach capability and the connected fan's `tach`
setting. A failed read does not qualify as a zero-RPM sample.
Find my fans follows the board table in chip channel order. Identify temporarily takes even
an unassigned header and restores it when the test ends. The guide uses the header role for
its initial profile choice and the change in RPM to suggest whether the fan reports speed.
Record the CPU vendor and family separately from the board and chip.

## 2. Choose the port

### Same chip, different board

1. Verify that the detection ID **and chip variant** match an existing driver. For example,
   NCT6687D and NCT6687DR share an ID. LibreHardwareMonitor distinguishes them using board models.
2. Add one description to the table in [fanctl-core/src/board.rs](../crates/fanctl-core/src/board.rs).
   Supply the display name, the exact manufacturer and product strings, the driver name, and the
   headers in chip channel order. Both registry strings must match, case-insensitively. Use board
   silkscreen names. Set `has_tach` from the header’s pinout. Header roles supply the CPU and pump assignments to board-aware code, and
   every pump role enforces a 50% floor. The built-in config uses CPU temperature to drive
   the CPU and pump headers and leaves the other headers to the BIOS.
   For a connected fan without a speed signal, check **No tach** on the Fans page and click
   **Apply**, or set `tach = false` in that fan’s `[[channel]]` entry. The setting defaults to true.
3. Exercise `Config::generic_for`, board-aware validation and the Fan Control importer with the new channel order. The importer uses `/lpc/<chip>/control/<index>` in chip order. Include a below-floor pump, a BIOS-only pump assigned via Find my fans, a tachless fan and an out-of-range index. Check the generated Default against the intended physical assignments. See [profile behavior](PROFILES.md) and [configuration validation](CONFIG.md).
4. The engine and the diagnostic CLI check the detected chip against that description before
   enabling control. Keep the number of described channels within the driver's capacity and the
   shared status limit of 16. Run the read-only verification in step 4 before any writes.

### New chip

1. Start from the supported flows in [chip.rs](../crates/fanctl-hw/src/chip.rs) and
   [nct6687d.rs](../crates/fanctl-hw/src/nct6687d.rs). Find the chip in LibreHardwareMonitor
   (MPL-2.0), under `LibreHardwareMonitorLib/Hardware/Motherboard`. Use `Lpc/Chip.cs` and
   `Lpc/LpcIO.cs` for identification, the chip class for its register sequences, and
   `SuperIOHardware.cs` for the board mapping and quirks. Use documented sources, cite the upstream
   files and revision in comments, and record every ported source in [NOTICE.md](../NOTICE.md).
   Never decompile or reverse-engineer Fan Control or vendor tools.
2. Add one driver module in `fanctl-hw`, export it in `lib.rs`, and register its detector in
   `chip.rs`. Port detection and reads first. Return absent/unknown hardware without selecting
   a driver, and propagate probe failures. Keep the detected module handle for access if the
   PawnIO module stores the selected slot and I/O ranges on that handle. Keep every probe and
   register batch under `Global\Access_ISABUS.HTP.Method`.
3. Decode each channel into `ChannelReading` (optional RPM, PWM scaled to 0–255, and manual/auto).
   Preserve missing readings. Add a board table entry so the owner can run step 4. During this
   phase, have the driver's write and recovery methods refuse operations.
4. After read verification, port the exact save, manual write, and BIOS restore sequences,
   including vendor gates, handshakes and delays. The driver owns its saved state format.
   Callers save the header and arm restoration before the first write. Preserve automatic
   control on exit, pause, Ctrl+C, console close, panic and Windows session end. Refuse manual
   writes while Fan Control is running and keep pumps at 50% or higher.

### AMD CPU

1. Add a CPU temperature source under `crates/fanctl-hw/src/cpu_temp/` and dispatch to it from
   `cpu_temp.rs` for the corresponding CPUID vendor. Implement `CpuTemperature` and return a
   package temperature in °C. This change needs no board-table edit when the board is supported.
2. Determine which CPU families and PawnIO modules the upstream implementation supports. Start
   from LibreHardwareMonitor's CPU package temperature implementation for the exact family. Cite
   the ported source and record it and any new PawnIO module in [NOTICE.md](../NOTICE.md).
3. Return a clear error for unsupported families or invalid readings. The engine treats a missing
   temperature as a missing sensor and uses its existing failsafe. Test the decoding and unit
   conversions with recorded or synthetic values, then have the owner verify the displayed CPU
   package temperature against a reference monitor in step 4.

## 3. Test without hardware

Run these in a regular terminal.

```text
cargo build --release
cargo test --workspace --no-fail-fast
cargo clippy --workspace --all-targets -- -D warnings
```

Add registry-string lookup tests and test any new chip's RPM, PWM and mode decoding with fixture
values. Extend the fake-board tests in `crates/fanctld/src/daemon.rs` to check that only described
headers can be taken, that a pump role at the new index enforces its floor, and that unknown
boards do no saves, writes or restores. Verify save-before-write, retries after a failed write,
and release on pause, Fan Control takeover, suspend and shutdown, and the startup hand-back of
headers recorded by an earlier process. Check the missing-sensor failsafe
when adding a CPU temperature source. Keep the NCT6687D and existing config tests passing.

If the window changes, regenerate its headless PNGs with
`cargo test -p fanctl -- --ignored shots`. When changing the status layout, bump the format
version and mapping name for an incompatible layout and test the size, field offsets, and version refusal. The status v3 limit is 16 physical headers and 16 custom sensors. History v1 has 16 fan slots and 32 sensor slots including CPU and GPU. Verify both mappings reject incompatible readers and history uses board order after a configuration switch.

## 4. Verify on the board (owner only)

1. In an administrator terminal, run `fanctl-poc --once` first. Compare the chip, header order,
   RPM, duty, mode and CPU temperature against the board manual and HWiNFO or LibreHardwareMonitor.
   Check reads with the reference monitor running to verify ISA bus coexistence. Share the output
   and resolve any discrepancies before trying a write.
2. Close Fan Control and any other fan controller. With the engine stopped, choose one system fan
   whose speed you can observe. Run `fanctl-poc set <idx> 40 --for 15` and check that its RPM
   follows and that `fanctl-poc --once` shows BIOS auto again after the run. Repeat at an
   appropriate higher duty or interrupt with Ctrl+C to check restoration. If a header stays
   manual, use `fanctl-poc release <idx>` or reboot to recover it before continuing.
3. Prepare a config with appropriate profiles and floors for the verified header roles. Start the
   engine only after single-header control and restoration work. Verify the reported board,
   controls and roles in the window. Check pause, resume, and normal exit, including that the
   fans return to BIOS auto. Verify Identify on a BIOS-controlled system header, loss and return of a sensor, Fan Control handover, and sleep/resume. Run `fanctl-poc hold <idx> 40` on a system header and check that its speed follows, that Ctrl+C and closing the terminal both return it to its curve, and that a fan held at 0% runs again afterwards. Run **Measure** on a system header and on the pump and compare the result with what the fans do. End the engine from Task Manager while it controls a fan, start it again and check that the log reports the header "left manual by an earlier process; verified automatic control" before control resumes. Record mode readback after hand-back and any recovery needed. Keep the pump at 50% or higher. Separate the actual engine/installer results from fake-board test results in the board page.

## Pull request checklist

- [ ] The board page records both registry strings, the exact chip variant, the channel order,
  the physical headers, and the read-only comparison with the reference monitor.
- [ ] Driver or CPU port comments and [NOTICE.md](../NOTICE.md) record the sources and licences.
- [ ] Workspace tests and all-targets Clippy pass cleanly. Headless screenshots are refreshed
  when affected.
- [ ] The report states which hardware steps the owner verified and which are still pending.
  Use “built and unit-tested, not run on hardware” when the owner has yet to run the port.
