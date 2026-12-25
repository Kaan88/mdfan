# Gigabyte B650 GAMING X AX V2

Experimental. The owner verified PCB revision 1.0 with BIOS F42e. Manual control
requires IT8689E revision 2 and a header initially in BIOS automatic mode.
The owner verified same-boot recovery after forced termination on 0.3.0-rc.1.

| Item | Expected value |
|---|---|
| BaseBoardManufacturer | `Gigabyte Technology Co., Ltd.` |
| BaseBoardProduct | `B650 GAMING X AX V2` |
| Monitor | ITE IT8689E, ID 0x8689, primary configuration port 0x2E. Revision 2, base 0x0A40 observed |
| CPU | AMD Raphael, family 19h model 61h, Tctl/Tdie over AMDFamily17 |
| GPU | Optional NVML device 0 core temperature |

## Headers

The [board manual, pp. 20–21](https://download.gigabyte.com/FileList/Manual/mb_manual_b650-gx-v2_1201_e.pdf)
lists five headers with a Sense pin. The owner confirmed the order below. The non-V2
B650 GAMING X AX mapping in LibreHardwareMonitor includes a sixth header.
Do not reuse that mapping for V2.

| Index | Verified connector | Role | Tach |
|---|---|---|---|
| 0 | CPU_FAN | CPU | Yes |
| 1 | SYS_FAN1 | System | Yes |
| 2 | SYS_FAN2 | System | Yes |
| 3 | SYS_FAN3_PUMP | Fan or pump, 50% minimum by default | Yes |
| 4 | CPU_OPT | Fan or pump, 50% minimum by default | Yes |

For a confirmed case fan on SYS_FAN3_PUMP, use **Find my fans** and select
**Case fan only (allows fan stop)** before assigning the desired profile.
Imports never infer the device from fan names or calibration data. An imported
profile with a minimum below 50% remains unassigned on this connector until
reviewed. The diagnostic CLI always enforces the pump floor.

CPU_OPT also defaults to pump protection. Review existing configurations before use; a minimum below 50% requires an explicit fan-only declaration.
Channel 5 is outside the board table.

## Registers

The diagnostic selects LDN 04 and verifies the base twice. It checks the bank,
vendor and configuration before reading at base + 5/+6 under the ISA bus mutex.
The extended duty register is reported only in manual mode. A dash in automatic
mode means unavailable. The mode bit describes automatic versus software control.

| Index | Tach low/high | Control | Extended duty |
|---|---|---|---|
| 0 | 0D/18 | 15 | 63 |
| 1 | 0E/19 | 16 | 6B |
| 2 | 0F/1A | 17 | 73 |
| 3 | 80/81 | 7F | 7B |
| 4 | 82/83 | A7 | A3 |

## Control and hand-back

Save both per-channel registers and, for indices 0–2, the output-enable bit
in register 13h. Reject an already manual header. The primary IT8689E uses
7Fh for manual mode followed by the extended duty byte. Restore the exact
firmware mode byte, the original enable bit and the duty byte. Check each
write and confirm automatic mode before clearing the pending bit.

The per-header state is also stored under the volatile HKLM software key
`mdfan/IT8689E` before arming `PendingHeaders`. It survives process termination
within the same boot. Recovery only targets recorded channels. With no valid
record, never infer an automatic temperature selector from a manual byte.
Restart the computer to recover a manual channel without a usable record.

## Verification

- Firmware strings checked against Windows. IT8689E identifiers seen in a Fan Control export.
- Synthetic RPM, duty, mode, temperature, importer and fake-board tests cover the mapping.
- Owner ran `fanctl-poc --once` with Fan Control active. Both temperatures and
  all five channels returned data. All five reported manual mode. A separate
  Fan Control IPC reading confirmed the five active indices, CPU Tctl/Tdie
  and GPU sources.
- [Physical isolation](https://github.com/Kaan88/mdfan/pull/25#issuecomment-7752198855)
  on combined build `f0999cc` confirmed all five labels. On standalone #25
  `9f3ad84` with the owner-test feature, the owner tested each header separately:
  [manual control and automatic readback passed](https://github.com/Kaan88/mdfan/pull/25#issuecomment-7752448765).
  SYS_FAN3_PUMP missed one initial RPM sample. No pump was attached. Raw register
  pairs were not captured for independent comparison.
- [Combined build `4f692c4`](https://github.com/Kaan88/mdfan/pull/25#issuecomment-7752303113)
  restored all five on S3 suspend, reacquired them on wake and restored them on
  graceful exit.
- A combined Windows build reported manual control on all five wired indices.
  During an installer update the previous engine logged automatic readback
  for all five. The restarted engine resumed control. This does not exercise
  interrupted recovery, suspend or an abrupt process exit.
- A zero command and zero register readback did not stop every attached fan.
  A zero command is not confirmation of zero RPM or a particular electrical mode.
- [Final owner report](https://github.com/Kaan88/mdfan/pull/25#issuecomment-7753911816):
  on 0.3.0-rc.1, after a forced engine exit and a scheduled-task start, all five
  automatic readbacks preceded renewed manual control. A maintenance stop and
  independent diagnostic confirmed all five automatic again. Reboot passed.
  The installer initially rejected a combined development profile containing
  `nvidia_profile`; retry with a compatible copy passed. This was not a stock upgrade.
- Standalone `9f3ad84`: Identify on SYS_FAN1, interruption by Pause and Fan Control
  handover passed. Six paired LibreHardwareMonitor comparisons differed by at most
  0.25 °C for CPU, 1 °C for GPU and board inputs, and 3.34 RPM for fans.
  Sensor-loss injection was skipped. No pump was attached.
- Holding a header at a fixed duty (`fanctl-poc hold`): built and unit-tested
  against a fake board, not run on this board.
- Measuring a fan (**Measure**, `fanctl-poc calibrate`): built and unit-tested
  against a simulated fan, not run on this board.

## Optional motherboard temperatures

On Sensors, choose **Add sensor → Board T1**, **Board T2** or **Board T5**.
These are one-based IT8689E inputs from registers 29h, 2Ah and 2Dh, read under
the same ISA lock as the fan snapshot. The driver rejects zero, 127 and negative
signed-byte readings. Each input can be used independently. Board sensor
placement has not been confirmed on V2, so these labels identify chip inputs.
Adding a reading does not assign it to any fan.
