# MSI MPG Z790 CARBON WIFI (MS-7D89)

The board mdfan was written for. Use this page as the template for a new board's page.

| | |
|---|---|
| Board | MSI MPG Z790 CARBON WIFI (MS-7D89), BIOS 1.J0 |
| Super I/O | Nuvoton **NCT6687D**, chip ID `0xD592` (revision `0x92`), config ports `0x4E`/`0x4F`, HWM base `0x0A20` |
| Variant note | LHM reports `nct6687d`. Later MSI boards (B840/B850/B860/X870/Z890) use the `NCT6687DR` variant with the same ID; LHM tells them apart by board model |
| CPU temperature | Intel i7-14700KF: package temperature from MSRs `0x1A2` (TjMax) and `0x1B1` (package thermal status), via the PawnIO `IntelMSR` module |
| GPU temperature | NVIDIA RTX 4070 Ti SUPER, core temperature from NVML (user mode, no driver needed) |
| Access | PawnIO `LpcIO` module; every access holds `Global\Access_ISABUS.HTP.Method` |
| Status | Read verified against HWiNFO. `set` / `release` reviewed against LHM, not yet run on hardware; the engine (`mdfan-engine.exe`) also not yet run against real fans |

## Headers

| Index | Header | Use on this machine | Tach |
|---|---|---|---|
| 0 | CPU_FAN | radiator fans | reports |
| 1 | PUMP_FAN | AIO pump (never below 50 %) | reports |
| 2 | SYS_FAN1 | back fan | reports |
| 3 | SYS_FAN2 | bottom fan | **0 RPM** with the budget fans used (see FANCONTROL-FINDINGS, finding 2) |
| 4 | SYS_FAN3 | empty | |
| 5 | SYS_FAN4 | side middle fan | **0 RPM** with the budget fans used |
| 6 | SYS_FAN5 | side fan | **0 RPM** with the budget fans used |
| 7 | SYS_FAN6 | empty | |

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

`fanctl-poc --once` with Fan Control running its `balanced` profile:

```
Detected NCT6687D (chip ID 0xD592, revision 0x92) at 0x4E/0x4F, HWM base 0x0A20
idx  header    label         RPM    PWM %   mode
0    CPU_FAN   Radiator         958   47.8  manual
1    PUMP_FAN  Pump            2898  100.0  manual
2    SYS_FAN1  Back             918   44.7  manual
3    SYS_FAN2  Bottom             0   44.7  manual
4    SYS_FAN3  (empty)            0    0.0  manual
5    SYS_FAN4  Side Middle        0   44.7  manual
6    SYS_FAN5  Side               0   44.7  manual
7    SYS_FAN6  (empty)            0   50.2  auto
```
