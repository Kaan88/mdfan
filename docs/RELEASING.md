# Releasing mdfan

1. Bump `[workspace.package].version` in `Cargo.toml`. Run `cargo test --workspace` and `cargo clippy --workspace --all-targets`, then commit the version and lockfile.
2. Build the setup locally with Inno Setup 6 installed.

   ```powershell
   ./tools/build-installer.ps1
   ./tools/make-update-manifest.ps1 -Version 0.2.0
   ```

   Replace `0.2.0` with the workspace version. The files are written to `installer/dist`.
3. The repository owner creates and pushes the matching tag. These commands use version `0.2.0`.

   ```powershell
   git tag -a v0.2.0 -m "Release mdfan 0.2.0"
   git push origin refs/tags/v0.2.0
   ```

The Windows release workflow checks the workspace version against the tag, builds the x64
installer, and publishes the release after all three assets have uploaded.

| Asset | Purpose |
|---|---|
| `mdfan-setup-<version>.exe` | Inno Setup installer for the window, engine and diagnostic CLI |
| `mdfan-update.txt` | Toolkit format-1 manifest for mdfan's Settings page, including the setup URL, SHA-256 and byte length |
| `hub.txt` | Hub format-1 catalog manifest for the same machine-wide setup, including its silent flags and uninstall key |

The window checks `mdfan-update.txt` from the latest release. When the user chooses to
update, Windows asks for elevation before running the verified setup. The `/UPDATE` flag
asks the installer to reopen the window through Explorer after installing. A window managed
by Hub leaves update checks and installation to Hub.
