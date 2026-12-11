# Security policy

mdfan's engine (`mdfan-engine.exe`) runs elevated from Program Files and talks to the
motherboard's fan controller through the PawnIO driver. Bugs that let an unelevated user or
program influence what the engine runs, loads, reads or writes, or that can leave fans stopped
or stuck at a fixed speed, are treated as security issues.

## Reporting a vulnerability

Please report privately through GitHub: **Security → Report a vulnerability** on this
repository (private vulnerability reporting). Don't open a public issue for it.

Include the mdfan version (Settings → About), Windows version, what you did, and what happened.
The engine log is at `%LOCALAPPDATA%\mdfan\engine.log`.

## Supported versions

Only the latest release gets fixes.

## If your fans are stuck

Run `"C:\Program Files\mdfan\fanctl-poc.exe" release all` in an administrator terminal: it
hands every fan header back to the BIOS. See the README's recovery section.
