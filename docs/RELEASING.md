# Releasing mdfan

The repository owner publishes a Windows x64 installer, a standalone updater manifest and a Hub catalog manifest from the same build. Check the [first-release review](review/REVIEW-2026-12-12.md), the [round-two outcomes](review/REVIEW-R2-2026-12-12.md) with their [deferred items](review/RELEASE-DEFERRED.md) and the [MSI](boards/msi-mpg-z790-carbon-wifi.md) and [Gigabyte](boards/gigabyte-b650-gaming-x-ax-v2.md) verification records before selecting a release commit. Record which manual-write, restore, upgrade and uninstall checks the board owner actually completed.

## Prepare and verify

1. Set `[workspace.package].version` in the root Cargo.toml and update Cargo.lock. Add a `## <version> - <date>` section to [CHANGELOG.md](../CHANGELOG.md) in the same commit: CI fails without one for the workspace version, and the release workflow publishes that section as the release notes (`tools/get-changelog.ps1` extracts it; `tools/test-get-changelog.ps1` covers it). The release tag must be exactly `v<version>`. The manifest generator accepts three numeric components and an optional dot-separated alphanumeric prerelease suffix, for example `0.2.0-rc.1`.
2. On Windows with Rust MSVC and the Windows SDK, run `cargo build --release`, `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets -- -D warnings`. Inspect the build output for resource compiler warnings. Check executable file versions and icons. Regenerate and inspect headless screenshots when the window changes with `cargo test -p fanctl -- --ignored shots`.
3. Compile the setup with Inno Setup 6 installed. The script builds all three executables and compiles the installer without launching it. It obtains each executable path from Cargo's compiler-artifact messages and checks the embedded product version against the requested installer version before invoking ISCC.

   ```powershell
   ./tools/build-installer.ps1
   ./tools/make-update-manifest.ps1 -Version 0.1.0
   ```

   Substitute the actual workspace version. The generated assets are in `installer/dist`. Before compiling, the script runs `tools/get-pawnio.ps1`, which provides the official PawnIO installer pinned in `installer/pawnio.ini` (release, URL, size and SHA-256; the only place they are defined). It reuses `installer/cache` when the cached file matches, otherwise downloads it, and fails on any mismatch. The `.iss` reads the same file and checks the hash again at compile time. `-Offline` uses only an already verified cached copy. `tools/test-get-pawnio.ps1` exercises the cache and mismatch paths without network access. To move to a newer PawnIO, update every value in `installer/pawnio.ini` together, including `UpgradesFrom` from its release notes. The script accepts `-Iscc` for an alternate compiler path. A resource-less binary or the optional window stand-in used for script compile checks is unsuitable evidence for a release package.

4. Review packaging with the owner. For an upgrade the installer asks the old engine to stop, replaces the binaries, starts the new logon task and waits for fresh running or paused telemetry. A hardware refusal, timeout or task failure produces a nonzero installer exit code. Unattended setup suppresses startup prompts and runs the PawnIO installer with `-silent`. Setup installs or upgrades PawnIO after the old engine has stopped and before copying files, as described in [Using mdfan](USING-MDFAN.md#setup-upgrade-and-uninstall). With an outstanding `PendingHeaders` record and no writer left running, it does that PawnIO step first, then runs the installed `fanctl-poc.exe release all` (or its own verified copy when that is missing) and continues only when the tool exits 0 and the record reads clear; otherwise it refuses with a nonzero exit code. On uninstall it only verifies the installation folder before the confirmation prompt, then runs `mdfan-engine uninstall --quiet` after confirmation and before removing files, aborts with every file in place when hand-back or task removal cannot be confirmed (with an outstanding record it tells the user to run Setup once, then uninstall), and retains user configurations. Setup and Uninstall accept only `{autopf}\mdfan`, defined once as `InstallDir` in `installer/mdfan.iss`. Verify the physical header modes and task state separately. The compile step and successful installer launch establish neither outcome.

## Tag and assets

Publishing the matching tag triggers the [release workflow](../.github/workflows/release.yml). It checks the tag against the workspace version, stops if CHANGELOG.md has no section for it, installs Inno Setup, builds the setup (downloading and verifying the pinned PawnIO installer through the same script), generates both manifests and creates a draft release. It uploads all four assets before publishing. A version containing a hyphen is marked as a prerelease. A rerun resumes the draft for the same tag, refreshes its notes from CHANGELOG.md, and corrects the draft's prerelease flag if it does not match the version; a published release with the wrong flag stops the run. It verifies SHA-256 and size for each asset, replaces incomplete draft assets, and checks them again before publishing. Published assets are immutable on a rerun. `tools/test-release-retry.ps1` exercises these paths against an in-memory release without network access.

| Asset | What to verify |
|---|---|
| `release-notes-<version>.md` | Same version section as the GitHub release body, UTF-8 up to 64 KiB. `tools/write-hub-notes.ps1` supplies `notes.file` and the first non-heading line as the `notes` fallback in `hub.txt`. |
| `mdfan-setup-<version>.exe` | Same x64 build of the window, engine and recovery CLI. Check installed version resources, install location and the bundled PawnIO installer (first install, upgrade from an older PawnIO, current PawnIO left alone) |
| `mdfan-update.txt` | Format 1, version and Windows x64 asset, exact repository tag/filename URL, lowercase SHA-256 and setup length in bytes. Generator requires a nonempty installer of at most 128 MiB |
| `hub.txt` | Hub format 1, app `mdfan`, same version, URL, byte length and hash. Platform `windows-x86_64`, kind `setup`, scope `machine`, executable and wait entry `mdfan.exe`, uninstall key `{F5D2FACA-CB5A-4FD8-ADC5-22D9113A56CD}_is1` |

Use the [manifest generator](../tools/make-update-manifest.ps1) and [Hub writer](../tools/write-hub-txt.ps1) with the same final installer. Editing the setup after hashing invalidates both manifests. The workflow contains the complete Hub invocation, including its silent arguments.

## Consumer behavior

The standalone window reads `mdfan-update.txt` from the latest release. It elevates the protected installed window. That helper fetches the selected release, verifies the staged installer under Program Files and launches it with fixed arguments `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /UPDATE`. The setup mutex covers installation. Update mode suppresses the ordinary finish-page launch and requests a window reopen through the desktop Explorer session.

Hub supplies `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART` and manages its own wait/launch behavior. Its per-user `managed\mdfan` marker disables the standalone updater. Confirm that both manifests describe the published installer itself, including its extension and exact case.
