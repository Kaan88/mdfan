# Security policy

mdfan's engine (`mdfan-engine.exe`) runs elevated from Program Files and talks to the
motherboard's fan controller through the PawnIO driver. Bugs that let an unelevated user or
program influence what the engine runs, loads, reads or writes, or that can leave fans stopped
or stuck at a fixed speed, are treated as security issues.

The engine's machine-wide named objects (writer lease, maintenance lock, stop request) admit
only SYSTEM and Administrators. A non-administrator program that creates one of those names
before mdfan can still keep the engine or Setup from starting until it ends; mdfan detects this
from the object's owner and says so instead of waiting silently.

## Reporting a vulnerability

Please report privately through GitHub: **Security → Report a vulnerability** on this
repository (private vulnerability reporting). Don't open a public issue for it.

Include the mdfan version (Settings → About), Windows version, what you did, and what happened.
The engine log is at `%LOCALAPPDATA%\mdfan\engine.log`.

## Supported versions

Only the latest release gets fixes.

## If your fans are stuck

Exit the engine from its tray icon, close Fan Control, then run
`& "$env:ProgramFiles\mdfan\fanctl-poc.exe" release all` in an administrator PowerShell: it
hands every fan header back to the BIOS and prints the result per header. If it reports a
failure, restart the computer. See the README's
[recovery steps](README.md#give-the-fans-back-to-the-bios).
