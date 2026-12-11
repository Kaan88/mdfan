# Instructions for coding agents

You are probably here to add support for someone's motherboard. Read these first, in order:

1. [README.md](README.md): what mdfan is and what state each part is in.
2. [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md): the procedure. Follow its phases; don't skip to writes.
3. [docs/boards/msi-mpg-z790-carbon-wifi.md](docs/boards/msi-mpg-z790-carbon-wifi.md): the one supported board, the
   template for yours.
4. [APP-PLAN.md](APP-PLAN.md) (the historical plan, with the old names) only if you are working on the engine, the
   window or the engine process.

## Hard rules

- **Never run anything elevated, and never run a command that writes to fan hardware** (`fanctl-poc set`, `release`,
  or any new write path). You build, test and lint. The human who owns the board runs hardware commands in an
  administrator terminal and pastes the output back to you.
- **Never decompile or reverse-engineer Fan Control or any vendor tool**, and never paste code or internal names
  obtained that way. Their licences forbid it. Port from LibreHardwareMonitor (MPL-2.0), CoolerControl (GPL-3.0),
  Linux hwmon drivers or datasheets, cite the source file in a comment, and list it in [NOTICE.md](NOTICE.md).
- **Keep the supported board working.** The NCT6687D code path and every existing test must pass unchanged.
- **Safety in write paths:** save the header's original state and arm the restore before the first write; restore BIOS
  automatic control on every exit path; hold the ISA bus mutex (`Global\Access_ISABUS.HTP.Method`) for every Super I/O
  access; refuse to write while Fan Control runs; never put a pump below 50 %.
- Don't claim hardware behaviour you haven't seen verified: say "built and unit-tested, not run on hardware" when that
  is the case.

## Commands

```
cargo build --release
cargo test --workspace
cargo clippy --workspace --tests          # must be warning-free
target\release\fanctl-poc.exe --help      # safe without admin
target\release\mdfan.exe --demo           # the window with sample data, no hardware
```

## Map

| Path | What |
|---|---|
| `crates/fanctl-hw` | hardware access: PawnIO, Super I/O detection, chip register maps, CPU/GPU temperatures. **Board-specific; your work goes here** |
| `crates/fanctl-core` | config format, validation, the shared-memory status block (the contract between engine and UI) |
| `crates/fanctl-core/src/fancontrol_import.rs` | pure converter from Fan Control JSON to a validated mdfan config and import notes |
| `crates/fanctl-engine` | the CoolerControl engine port; pure logic, board-independent |
| `crates/fanctl` | the window, `mdfan.exe` (markdown-shared-rs toolkit; follow that toolkit's `docs/PORTING.md`) |
| `crates/fanctld` | the engine process, `mdfan-engine.exe`: runs elevated from the "mdfan engine" logon task, drives the fans, owns the tray icon; never run it yourself |
| `crates/fanctl-poc` | the diagnostic CLI used to verify a board: `--once`, `set`, `release`, `log` |
| `tools/`, `crates/fanctl-engine/examples/replay.rs` | the parity check against Fan Control |
