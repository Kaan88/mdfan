# MSI MPG Z790 CARBON WIFI (MS-7D89)

The board mdfan was written for. Use this page as the template for a new board's page.

| | |
|---|---|
| Board | MSI MPG Z790 CARBON WIFI (MS-7D89); the read checks used BIOS 1.J0 |
| Super I/O | Nuvoton **NCT6687D**, chip ID `0xD592` (revision `0x92`), config ports `0x4E`/`0x4F`, HWM base `0x0A20` |
| Variant note | LHM reports `nct6687d`. Later MSI boards (B840/B850/B860/X870/Z890) use the `NCT6687DR` variant with the same ID; LHM tells them apart by board model |
| CPU temperature | Intel package temperature from MSRs `0x1A2` (TjMax) and `0x1B1` (package thermal status), via the PawnIO `IntelMSR` module. The read checks used a 14th-generation Intel Core CPU |
| GPU temperature | NVIDIA device 0 core temperature from the NVIDIA driver’s user-mode NVML library |
| Access | PawnIO `LpcIO` module; every access holds `Global\Access_ISABUS.HTP.Method` |
| Status | Diagnostic reads verified against HWiNFO. The owner verified engine control and hand-back on pause and normal exit. See [Verification](#verification) |

Firmware identity, read with `reg query` from `HKLM\HARDWARE\DESCRIPTION\System\BIOS`:

| Registry value | Observed string |
|---|---|
| `BaseBoardManufacturer` | `Micro-Star International Co., Ltd.` |
| `BaseBoardProduct` | `MPG Z790 CARBON WIFI (MS-7D89)` |

## Headers

| Index | Header | Role | Tach pin |
|---|---|---|---|
| 0 | CPU_FAN | CPU | Yes |
| 1 | PUMP_FAN | Pump (50% minimum) | Yes |
| 2 | SYS_FAN1 | System | Yes |
| 3 | SYS_FAN2 | System | Yes |
| 4 | SYS_FAN3 | System | Yes |
| 5 | SYS_FAN4 | System | Yes |
| 6 | SYS_FAN5 | System | Yes |
| 7 | SYS_FAN6 | System | Yes |

All eight headers have a tach pin. The RPM values below reflect the fans connected at the time.
For a fan without a speed signal, check **No tach** on the Fans page or set `tach = false`
in its `[[channel]]` entry.

## Registers (NCT6687D, EC space through the page/index/data ports at base + 4/5/6)

| What | Register |
|---|---|
| RPM, channel *i* | `320 + 2i` (high byte), `321 + 2i` (low byte) |
| PWM output (read), channel *i* | `352 + i` |
| Control mode bits (bit *i* = manual) | `2560` |
| PWM command, channel *i* | `2600 + i` |
| PWM write request / handshake | `2561` (start `0x80`, complete `0x40`) |

The sequences (save the default, set manual, restore) are in `crates/fanctl-hw/src/nct6687d.rs`, ported from LHM's
`Nct677X.cs`.

## Evidence

Fan readings from a historical `fanctl-poc --once` snapshot while Fan Control was running. Manual mode in this capture reflects the other controller. Later engine tests are recorded below.

```
Detected NCT6687D (chip ID 0xD592, revision 0x92) at 0x4E/0x4F, HWM base 0x0A20
idx  header       RPM  PWM %   mode
0    CPU_FAN      958   47.8  manual
1    PUMP_FAN    2898  100.0  manual
2    SYS_FAN1     918   44.7  manual
3    SYS_FAN2       0   44.7  manual
4    SYS_FAN3       0    0.0  manual
5    SYS_FAN4       0   44.7  manual
6    SYS_FAN5       0   44.7  manual
7    SYS_FAN6       0   50.2  auto
```

The diagnostic 50% pump boundary maps to PWM 128/255. Probe errors attempt to leave configuration mode before releasing the ISA lock. Failed PWM transactions attempt to complete the request handshake before the caller restores the header. These write and recovery paths require owner verification.

## Verification

| Check | State |
|---|---|
| Chip detection, temperatures, RPM, PWM and mode reads (`fanctl-poc --once`) | Compared with HWiNFO on this board |
| Single-header write and restore (`fanctl-poc set`, `release`) | Built and unit-tested, not run on hardware |
| Engine control, pause, resume and tray Exit | Owner verified on #26 build `fbe17a8`: six motherboard headers returned to BIOS on pause and normal exit, zero unconfirmed hand-backs |
| NVIDIA display driver reinstall (2026-12-17) | Owner verified monitoring on `e036b3f`: 189 consecutive ticks, two missing GPU samples, automatic recovery 2.266 s after the first miss, no controller or worker restart. Manual GPU control was off. |
| Applying a curve edit to a running fan (2026-12-16) | Owner verified on `0370382` that the edit did not reapply the startup boost. Physical stop and timed restart still need verification on a fan that supports zero RPM. |
| Identify and stall alerts | Built and unit-tested against a fake board, not run on hardware |
| Holding a header at a fixed duty (`fanctl-poc hold`) and its end by lease, pause and restart from 0 RPM | Built and unit-tested against a fake board, not run on hardware |
| Measuring a fan (**Measure**, `fanctl-poc calibrate`): top speed, lowest steady duty and starting duty | Built and unit-tested against a simulated fan, not run on hardware |
| Startup hand-back of recorded headers and the **Header recovery needed** state | Built and unit-tested, not run on hardware |
| Recovery handshake after a failed PWM command write | Built and unit-tested, not run on hardware |
| 250 ms snapshot deadline with a busy EC | Built and unit-tested, not run on hardware |
| Suspend hand-back (1.5 s, CPU and pump first) and wake | Built and unit-tested, not run on hardware |
| Fan Control recheck under the bus lock before every manual write | Built and unit-tested, not run on hardware |
| Setup and Uninstall (fresh, upgrade, cancelled and aborted uninstall, absent task), unelevated `stop`/`install`/`uninstall`, failed standalone update | Owner upgraded between test builds on 2026-12-17 with confirmed motherboard hand-back and automatic startup. Other paths still need a disposable Windows install. |
| PawnIO DLL permission check | A unit test passes the policy on an installed PawnIO folder when one is present; not run inside an installed engine |
| Task Scheduler restarting the engine after a nonzero exit | Not verified |

Record each owner check here with its date and result when it is done. The review records list the same open items: [round-two to round-four outcomes](../review/REVIEW-R2-2026-12-12.md).
