# Adding support for your board

mdfan supports one board (MSI MPG Z790 CARBON WIFI, Nuvoton NCT6687D). This guide is for adding another, as a fork or
a pull request. It is written for a **board owner working with an LLM coding agent**: the agent reads, ports and
tests code; the owner runs everything that touches the hardware. Agents: read [AGENTS.md](../AGENTS.md) first.

The original author is not developing mdfan further. Pull requests are welcome, but reviews may be slow or not come;
the licence (GPL-3.0) lets you fork and publish your own version freely.

## Ground rules

1. **Hardware safety.** A wrong register write can stop a pump or a CPU fan. So:
   - an agent never runs mdfan elevated and never runs a command that writes to hardware; it builds, tests and lints;
   - support is added in two phases, **read-only first**, writes only after the reads are verified on the board;
   - every write path saves the header's original state first and restores BIOS automatic control on every exit
     (normal end, Ctrl+C, panic, console close). Copy the guard in `crates/fanctl-poc/src/control.rs`;
   - every access to the Super I/O holds the global ISA bus mutex `Global\Access_ISABUS.HTP.Method`, as HWiNFO,
     LibreHardwareMonitor and Fan Control do (`crates/fanctl-hw/src/isa_mutex.rs`);
   - a pump header never goes below 50 %; writes refuse to run while Fan Control (or another controller) runs.
2. **Where code may come from.**
   - **LibreHardwareMonitor** (MPL-2.0) is the main reference for chips and boards: port from it, cite the upstream
     file in a comment, add it to [NOTICE.md](../NOTICE.md).
   - **CoolerControl** (GPL-3.0) for engine behaviour; its Linux kernel drivers' sources (`nct6775`, `it87`,
     `nct6687d` out-of-tree) are also good register references, with their licences respected.
   - Chip datasheets.
   - **Never decompile Fan Control or a vendor's tool** (MSI Center, Armoury Crate, ...). Their licences forbid it.
     Observing what they do with `fanctl-poc log` is fine.
3. **Don't break the supported board.** The NCT6687D path and its tests must keep passing unchanged.

## Step 1: identify the hardware (owner)

Collect, and give the agent:

- board vendor and model: `Get-CimInstance Win32_BaseBoard | Select Manufacturer, Product` in PowerShell;
- the Super I/O or embedded controller: HWiNFO, sensors-only mode, shows it as the motherboard sensor's name (e.g.
  "Nuvoton NCT6798D", "ITE IT8689E"); LibreHardwareMonitor shows the same under the motherboard;
- which header is which: the board manual's header names, plus what is plugged into each (and which one is a pump);
- the CPU (Intel or AMD) and GPU (NVIDIA, AMD, Intel);
- a screenshot of HWiNFO's fan RPMs and duties, to check mdfan's reads against later.

## Step 2: find your chip in LibreHardwareMonitor (agent)

Clone <https://github.com/LibreHardwareMonitor/LibreHardwareMonitor> and look under
`LibreHardwareMonitorLib/Hardware/Motherboard/`:

- `Lpc/Chip.cs`: the chip IDs; `Lpc/LpcIO.cs`: how each chip is detected (config ports `0x2E`/`0x4E`, the ID
  registers, the logical device holding the hardware monitor, its base address);
- the chip class: `Lpc/Nct677X.cs` (Nuvoton NCT67xx, including NCT6687D), `Lpc/IT87XX.cs` (ITE), `Lpc/F718XX.cs`
  (Fintek), `Lpc/W836XX.cs` (Winbond). Some boards control fans through an embedded controller instead (search the
  `Lpc/EC` folder and the vendor names);
- `SuperIOHardware.cs`: per-board setup: sensor and fan names, which controls exist, and quirks;
- `Identification.cs` / `Model.cs`: how LHM recognises the board model.

Write down, for your chip: detection, the RPM registers, the duty (PWM) read and command registers, the manual/auto
mode register and bit layout, the save-default and restore sequences, and any write handshake. Cite file and line.

Then decide which case you are in:

| Case | Work |
|---|---|
| **Same chip (NCT6687D), different board** | Mostly a board description: header names, pump index, labels. Check the NCT6687D vs NCT6687DR distinction in `LpcIO.cs` (MSI 800-series boards use DR) |
| **Another Nuvoton NCT67xx** | A new register map from the same `Nct677X.cs`; the access method (EC space vs bank-switched) may differ |
| **ITE, Fintek, Winbond** | A new chip module ported from its LHM class. On Gigabyte boards with ITE chips, LHM disables the board's own controller while it sets values, so the two don't fight (`IT87XX.cs`, `Lpc/GigabyteController.cs`, `IsaBridgeGigabyteController.cs`, `EcioPortGigabyteController.cs`): port that too |
| **Embedded controller boards** | Port LHM's EC code for your vendor; may need another PawnIO module |
| **AMD CPU** | A new temperature source: the PawnIO `AMDFamily17` module from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) and LHM's `Hardware/Cpu/Amd17Cpu.cs` |
| **AMD or Intel GPU** | A new GPU temperature source (LHM's `Hardware/Gpu`, or the vendor's library); NVIDIA uses NVML (`gpu_temp.rs`) |

## Step 3: make the code board-generic (agent, first contributor)

Today the code assumes the one board. These are the places (paths from the repository root):

| Assumption | Where |
|---|---|
| Only chip ID `0xD592` is accepted | `crates/fanctl-hw/src/superio.rs`, `detect_nct6687d`, `probe_port` |
| The NCT6687D register map and write sequences | `crates/fanctl-hw/src/nct6687d.rs` |
| Intel package temperature through MSRs | `crates/fanctl-hw/src/cpu_temp.rs`, module `IntelMSR.bin` in `crates/fanctl-hw/modules` |
| NVIDIA core temperature through NVML | `crates/fanctl-hw/src/gpu_temp.rs` |
| The engine process's board access: PawnIO, the chip, the CPU/GPU temperature sources | `crates/fanctld/src/board.rs` (`RealBoard`) |
| 8 channels, pump on channel 1, pump floor 50 % | `CHANNEL_COUNT`, `PUMP_CHANNEL`, `PUMP_MIN_DUTY` in `crates/fanctl-core/src/config.rs`; the status block's arrays in `status.rs` |
| Header names and labels | `crates/fanctl-poc/src/main.rs` (the table near the top and in its tests), `crates/fanctld/src/daemon.rs` (`header_name`), `crates/fanctl/src/logic.rs`, `control.rs` messages |
| The example config is the test machine's old profile | `Config::example()` in `crates/fanctl-core/src/config.rs`; the built-in default is `Config::generic()` |
| The UI's demo data | `crates/fanctl/src/demo.rs` |

The first port to another board should introduce the abstraction, not a second copy:

- a `FanChip` trait in `fanctl-hw` with what `Nct6687D` already does: `channel_count`, `read_snapshot`,
  `save_default`, `set_manual(index, raw)`, `restore_default`, `release_to_auto`; `Nct6687D` implements it unchanged;
- detection that returns a `Box<dyn FanChip>` (or an enum) from the chip ID, keeping the "one PawnIO module handle per
  probed port" rule documented in `superio.rs`;
- a `Board` description: name, chip, header names, which channel is a pump, chosen from `Win32_BaseBoard` and the chip
  ID, with a fallback of generic names (`FAN1`...) for unknown boards;
- `CHANNEL_COUNT` stays the maximum (raise it if your chip has more headers; the status block layout version in
  `status.rs` must then be bumped);
- the pump channel becomes a per-board value instead of a constant.

The engine (`fanctl-engine`), the engine process's state machine (`fanctld`, behind its `Board` trait) and the config
format are board-independent; leave them alone unless you need a new sensor or curve type.

## Step 4: read-only support (agent writes, owner verifies)

1. Port detection and the read paths only. Unit-test every decoding function (RPM bytes, mode bits, percentages)
   with values from the chip's register map.
2. `cargo test --workspace` and `cargo clippy --workspace --tests` clean.
3. The owner runs, in an administrator terminal, `target\release\fanctl-poc.exe --once` and compares it with HWiNFO:
   every RPM within a few percent, the duties matching, the modes plausible. Run it with Fan Control/HWiNFO open too:
   reads must coexist.

Don't start on writes until this matches.

## Step 5: writes (agent writes, owner verifies)

1. Port save-default, set-manual and restore exactly as LHM does them, including any handshake and delays.
2. Keep the policy in `control.rs` as it is: refuse while Fan Control runs, save the state, arm the restore guard
   **before** the first write, hold the ISA mutex per batch.
3. The owner tests on a fan they can see and hear, not the pump or CPU fan first:
   `fanctl-poc set <idx> 40 --for 15`, then `set <idx> 80 --for 15`: the RPM must follow, and the header must return to
   the BIOS's control afterwards (`--once` shows `auto`). Then `release all`.
4. Only then the CPU fan and the pump (the pump stays at 50 % or more).

## Step 6: the pull request (or your fork's release)

- A board page `docs/boards/<vendor>-<model>.md` written like
  [msi-mpg-z790-carbon-wifi.md](boards/msi-mpg-z790-carbon-wifi.md): chip, ports, header table, registers, and the
  `--once` output next to the HWiNFO values.
- NOTICE.md lists every file you ported from.
- Tests for the new decoding, and the existing tests unchanged and passing.
- State plainly what was verified on hardware and what was not.
