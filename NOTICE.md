# Third-party code and sources

mdfan is GPL-3.0-or-later. It contains ports of, or embeds, the following. The `reference/` folder that the source
comments mention held local copies of these sources while porting; it is not committed. Use the upstream links below.

## CoolerControl (GPL-3.0-or-later)

`crates/fanctl-engine` ports the algorithms of CoolerControl's daemon at commit `0d73fb9`
(<https://gitlab.com/coolercontrol/coolercontrol>), under `coolercontrold/daemon/src`:

| Ported to | From |
|---|---|
| `crates/fanctl-engine/src/curve.rs` | `engine/utils.rs` (`normalize_profile`, `interpolate_profile`) |
| `crates/fanctl-engine/src/functions.rs` | `engine/processors/functions.rs`, `engine/processors/profiles.rs` |
| `crates/fanctl-engine/src/sensors.rs` | `repositories/custom_sensors_repo.rs` |
| `crates/fanctl-engine/src/lib.rs` | `engine/commanders/graph.rs` (processor order), `engine/commanders/mix.rs` (`MixFold` arithmetic); tests from `engine/tests.rs` |

Deliberate differences are marked `NOTE(port)` in the source.

## LibreHardwareMonitor (MPL-2.0)

`crates/fanctl-hw` ports register sequences from LibreHardwareMonitor 0.9.6
(<https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>). Source comments cite the files by the short names
below; line numbers refer to 0.9.6.

| Name in comments | Upstream file (under `LibreHardwareMonitorLib/`) |
|---|---|
| `Nct677X.cs` | `Hardware/Motherboard/Lpc/Nct677X.cs` (the `Chip.NCT6687D` paths) |
| `Lpc_LpcIO_detection.cs` | `Hardware/Motherboard/Lpc/LpcIO.cs` (Super I/O detection) |
| `LpcPort.cs`, `PawnIo_LpcIo.cs` | `Hardware/Motherboard/Lpc/LpcPort.cs`, `KernelDriver/PawnIo/LpcPort.cs` |
| `IntelCpu.cs` | `Hardware/Cpu/IntelCpu.cs` |
| `IntelMsr.cs`, `PawnIo.cs` | `KernelDriver/PawnIo/IntelMsr.cs`, `KernelDriver/PawnIo/PawnIo.cs` |
| `Mutexes.cs` | `Hardware/Mutexes.cs` |
| `SuperIOHardware.cs`, `Chip.cs` | `Hardware/Motherboard/SuperIOHardware.cs`, `Hardware/Motherboard/Lpc/Chip.cs` |

MPL-2.0 allows this combination with the GPL (MPL-2.0 §3.3).

The IT8689E diagnostic and AMD temperature ports use LibreHardwareMonitor
[920c7823](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/tree/920c78236589abfe7431eb077495ffc7603424bd/LibreHardwareMonitorLib)
(MPL-2.0), specifically `Hardware/Motherboard/Lpc/{LpcIO,IT87XX}.cs`,
`KernelDriver/RawSuperIoRegister.cs`, `KernelDriver/PawnIo/{LpcPort,AmdFamily17}.cs`,
`Hardware/Cpu/Amd17Cpu.cs` and `Hardware/Mutexes.cs`.

## PawnIO modules (LGPL-2.1)

`crates/fanctl-hw/modules/LpcIO.bin`, `IntelMSR.bin` and `AMDFamily17.bin` are the signed modules from
<https://github.com/namazso/PawnIO.Modules>, unmodified, as shipped with LibreHardwareMonitor. Their source is in that
repository.

## PawnIO installer (bundled with Setup)

The Windows setup bundles `PawnIO_setup.exe`, the official PawnIO installer from
<https://github.com/namazso/PawnIO.Setup>, signed by namazso and redistributed unmodified. Its release, URL and
SHA-256 are pinned in `installer/pawnio.ini`, and the build checks the download against them. Setup runs it only when
PawnIO is missing or older than that release. Uninstalling mdfan leaves PawnIO installed.

The window's **Settings → Updates** can also install a newer PawnIO release. It downloads the same unmodified
`PawnIO_setup.exe` from that repository's latest release and runs it only after Windows confirms namazso's
Authenticode signature; mdfan does not redistribute that copy.

The PawnIO driver is licensed GPL-2.0-or-later with a special exception described in its README. Its source is at
<https://github.com/namazso/PawnIO>. The PawnIO.Setup repository has no licence file; the installer itself states
"This installer can be redistributed unmodified."

## markdown-shared-rs

The UI (`crates/fanctl`) is built on <https://github.com/Kaan88/markdown-shared-rs>, pinned by commit in `Cargo.toml`.

## Fan Control

Nothing from Fan Control's code is used. Fan Control is closed source and its licence forbids decompiling and
reverse-engineering. Its behaviour was observed from the outside only, and its public help texts
(<https://github.com/Rem0o/FanControl.i18n>, MIT) were read. See [docs/FANCONTROL-FINDINGS.md](docs/FANCONTROL-FINDINGS.md).
