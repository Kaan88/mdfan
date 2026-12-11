# MSI MPG Z790 CARBON WIFI (MS-7D89)

The board mdfan was written for. Use this page as the template for a new board's page.

| | |
|---|---|
| Board | MSI MPG Z790 CARBON WIFI (MS-7D89), BIOS 1.J0 |
| Super I/O | Nuvoton **NCT6687D**, chip ID `0xD592` (revision `0x92`), config ports `0x4E`/`0x4F`, HWM base `0x0A20` |
| Variant note | LHM reports `nct6687d`. Later MSI boards (B840/B850/B860/X870/Z890) use the `NCT6687DR` variant with the same ID; LHM tells them apart by board model |
| CPU temperature | Intel i7-14700KF: package temperature from MSRs `0x1A2` (TjMax) and `0x1B1` (package thermal status), via the PawnIO `IntelMSR` module |
| GPU temperature | NVIDIA RTX 4070 Ti SUPER, device 0 core temperature from the NVIDIA driver’s user-mode NVML library |
| Access | PawnIO `LpcIO` module; every access holds `Global\Access_ISABUS.HTP.Method` |
| Status | Diagnostic reads verified against HWiNFO. Manual writes, restoration and the controlling engine are built and unit-tested, not run on hardware |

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

Fan readings from a historical `fanctl-poc --once` snapshot while Fan Control was running. Manual mode in this capture reflects the other controller. The first mdfan write and restore checks remain pending.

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
