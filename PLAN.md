# Historical plan for fanctl-poc

> Archived PoC design. The phases, example wiring and commands below describe the original experiment. Use the [README](README.md) for installation, recovery and current hardware verification, and [NOTICE.md](NOTICE.md) for the upstream sources.

Goal: prove that a small Rust program can read and set fans on this machine without Fan Control. It's a proof of concept, not a replacement yet.

## Hardware (this machine)

- Board: MSI MPG Z790 CARBON WIFI (MS-7D89), BIOS 1.J0, Super I/O **NCT6687D** (Fan Control's sensor library reports it as `nct6687d`, not the `NCT6687DR` variant).
- CPU: Intel i7-14700KF. Package temp = MSR `IA32_PACKAGE_THERM_STATUS` (0x1B1) bits 22:16 subtracted from TjMax (MSR `IA32_TEMPERATURE_TARGET` 0x1A2 bits 23:16).
- GPU: RTX 4070 Ti SUPER. Core temp via NVML (`nvml.dll`, user mode, no driver needed).
- Fan channels (index = NCT6687D fan/control index):

| idx | header | label | notes |
|---|---|---|---|
| 0 | CPU_FAN | CPU cooler | reports RPM |
| 1 | PUMP_FAN | Pump | reports RPM |
| 2 | SYS_FAN1 | case fan | reports RPM |
| 3 | SYS_FAN2 | case fan | budget fan, **always reads 0 RPM** |
| 4 | SYS_FAN3 | (empty) | nothing connected |
| 5 | SYS_FAN4 | case fan | **always reads 0 RPM** |
| 6 | SYS_FAN5 | case fan | **always reads 0 RPM** |
| 7 | SYS_FAN6 | (empty) | nothing connected |

## Hardware access

- Kernel access goes through **PawnIO** (installed: `C:\Program Files\PawnIO\PawnIOLib.dll`; C API in `reference/PawnIOLib.h`). It must run elevated (admin).
- Signed PawnIO modules from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) (LGPL-2.1), the same binaries LibreHardwareMonitor ships: `modules/LpcIO.bin` (Super I/O + port I/O) and `modules/IntelMSR.bin` (MSR reads). Embed them with `include_bytes!`.
- Module function names: LpcIO: `ioctl_pio_inb`, `ioctl_pio_outb`, `ioctl_superio_inb`, `ioctl_superio_inw`, `ioctl_superio_outb`, `ioctl_select_slot`, `ioctl_find_bars`. IntelMSR: `ioctl_read_msr`. See `reference/lhm/PawnIo_LpcIo.cs` and `IntelMsr.cs` for argument layouts.
- Every Super I/O / EC access must hold the global ISA bus mutex `Global\Access_ISABUS.HTP.Method` (shared with HWiNFO, Fan Control, etc.). See `reference/lhm/Mutexes.cs`.
- Reference code: LibreHardwareMonitor 0.9.6 (MPL-2.0), the relevant files copied to `reference/lhm/` (not committed; upstream paths in [NOTICE.md](NOTICE.md)). Port from it rather than guessing:
  - `Lpc_LpcIO_detection.cs`: Super I/O detection (config ports 0x2E/0x4E, chip ID, HWM base address).
  - `Nct677X.cs`: NCT6687D register map. Take the `Chip.NCT6687D` paths only: RPM registers, PWM read, control mode, write and restore (`SetControl` / `RestoreDefaultFanControl`).
  - `IntelCpu.cs`: TjMax and package temperature.

## Phases

### Phase 1: read-only status (done, verified on hardware against HWiNFO)
A binary `fanctl-poc` that, run as admin:
- detects the NCT6687D through PawnIO and prints its base address;
- every second shows a status table: CPU package temp, GPU core temp, and for each channel 0–7 the label, RPM, current PWM %, and control mode;
- `--once` prints one snapshot and exits.

There are **no writes to fan-control registers** in this phase. Only the config-mode port writes needed for detection, exactly as LHM does them, are allowed.

Done when: it builds, unit tests pass, and run as admin its RPMs and percentages match what HWiNFO/Fan Control show (checked by the user, with Fan Control closed or open).

### Phase 2: guarded write (done; reviewed against LHM, not yet run on hardware)
- `fanctl-poc set <idx> <percent> --for <seconds>`: save the channel's initial mode and PWM, switch to manual, set the percent, show live RPM for the duration, then restore the BIOS default exactly as LHM's restore path does.
- Restore also runs on Ctrl+C and on panic.
- Refuse to run if Fan Control is running.
- Done when: setting Back (idx 2) to 40% and then 80% shows its RPM following (~860 / ~1450 RPM per Fan Control's calibration), and control goes back to the BIOS afterwards.

### Phase 3 (later, not part of the PoC)
Port the balanced profile: time averages, mix sensors, graph curves with hysteresis, step limits, the sync to Back, and running at logon.

## Rules for automated contributors (LLM agents)
- Don't run the binary elevated, and never run any command that writes to hardware. Building, `cargo test`, `cargo clippy` and `--help` are fine; hardware runs are for the human owner of the board.
- Keep it small: one binary crate, a few modules, few dependencies.
