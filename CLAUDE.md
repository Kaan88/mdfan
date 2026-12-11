# Working on mdfan

Follow [AGENTS.md](AGENTS.md) for the crate map, hardware restrictions, Git scope, and build commands.
For configuration changes, preserve the per-user selector and original legacy file. Validate reloads and imports for the detected board. See [the TOML reference](docs/CONFIG.md) and [profile behavior](docs/PROFILES.md).

Start ports with [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md).

- Put registry matches, chip names and header roles in `crates/fanctl-core/src/board.rs`.
- Put register access in a `Chip` driver in `fanctl-hw`. Put CPU package temperature sources
  under `fanctl-hw/src/cpu_temp/`.
- Use hardware-free tests, including the fake board in `fanctld`. Only the board owner runs
  hardware commands, in the read-only, single-header, then engine order in the guide.
- Keep status v3 and the separate history v1 compatible across both processes. Verify control messages, stale-reader handling and per-header restore outcomes when changing the engine/window contract.
- Use published sources, cite the ported files and update [NOTICE.md](NOTICE.md).
