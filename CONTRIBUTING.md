# Contributing

Thanks for helping. A few things matter more here than in most projects, because mdfan drives
real fans from an elevated process.

- **Read [AGENTS.md](AGENTS.md) first.** It is the map of the crates and the rules, for people
  and coding agents alike.
- **Never test against real hardware unless it's your own board and you mean to.** The test suite
  uses a fake board; `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
  must pass, and CI runs both on Windows.
- **A test per behaviour**, failing without the fix. Don't weaken or skip existing tests.
- **Another motherboard:** follow [docs/ADDING-A-BOARD.md](docs/ADDING-A-BOARD.md). A board with an
  already supported chip is one entry in the board table; a new chip is a driver plus an entry.
- **Keep it neutral:** no personal fan names, paths or profiles in code, docs or screenshots.
- **User-visible changes get a line in [CHANGELOG.md](CHANGELOG.md)** under Unreleased.
- **Docs change with the code.** If behaviour changes, update README.md and the guide in `docs/`
  that describes it in the same pull request.
- Questions and ideas go to [Discussions](https://github.com/Kaan88/mdfan/discussions);
  security problems to private vulnerability reporting ([SECURITY.md](SECURITY.md)).
