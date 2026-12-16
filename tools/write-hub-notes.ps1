param([Parameter(Mandatory)][string]$Version, [string]$Dist = 'installer/dist',
      [string]$Path = (Join-Path $PSScriptRoot '..\CHANGELOG.md'))
$ErrorActionPreference = 'Stop'
$notes = & "$PSScriptRoot/get-changelog.ps1" -Version $Version -Path $Path
if ([Text.Encoding]::UTF8.GetByteCount($notes) -gt 64KB) { throw 'Hub release notes exceed 64 KiB.' }
$file = "release-notes-$Version.md"
[IO.File]::WriteAllText((Join-Path $Dist $file), $notes, [Text.UTF8Encoding]::new($false))
# Hub shows a one-line fallback until the Markdown asset loads.
$summary = $notes -split "`n" | Where-Object { $_.Trim() -and $_ -notmatch '^#' } | Select-Object -First 1
if (!$summary) { $summary = $notes }
@{ Notes = ($summary -replace '^[-*] ', '') -replace '`', ''; NotesFile = $file }
