$ErrorActionPreference = 'Stop'
# Offline checks for tools/get-changelog.ps1 against throwaway changelogs.
$script = Join-Path $PSScriptRoot 'get-changelog.ps1'
$dir = Join-Path ([IO.Path]::GetTempPath()) ("changelog-test-" + [guid]::NewGuid())
New-Item -ItemType Directory $dir | Out-Null
function Write-Log($Text) {
    $path = Join-Path $dir 'CHANGELOG.md'
    [IO.File]::WriteAllText($path, $Text)
    $path
}
function Assert-Throws($Version, $Path, $Like) {
    try { & $script -Version $Version -Path $Path | Out-Null } catch {
        if ($_.Exception.Message -notlike $Like) { throw "Unexpected error for ${Version}: $($_.Exception.Message)" }
        return
    }
    throw "Expected an error for $Version."
}
try {
    $log = Write-Log "# Changelog`n`nIntro.`n`n## 1.1.0-rc.1 - 2026-01-02`n`n- Candidate.`n`n## 1.1.0 - 2026-01-03`n`n- Added a thing.`n- Fixed another.`n`n## 1.0.0 - 2026-01-01`n`nFirst.`n"
    $notes = (& $script -Version '1.1.0' -Path $log) -join "`n"
    if ($notes -cne "- Added a thing.`n- Fixed another.") { throw "Wrong 1.1.0 section: [$notes]" }
    $notes = (& $script -Version '1.0.0' -Path $log) -join "`n"
    if ($notes -cne 'First.') { throw "Wrong last section: [$notes]" }
    $notes = (& $script -Version '1.1.0-rc.1' -Path $log) -join "`n"
    if ($notes -cne '- Candidate.') { throw "Wrong prerelease section: [$notes]" }
    Assert-Throws '1.2.0' $log '*no section for 1.2.0*'
    Assert-Throws '1.1' $log '*no section for 1.1*'
    Assert-Throws '2.0.0' (Write-Log "## 2.0.0 - 2026-02-01`n`n## 1.0.0`n`nFirst.`n") '*section for 2.0.0 is empty*'
    Assert-Throws '2.0.0' (Write-Log "## 2.0.0`n") '*section for 2.0.0 is empty*'
    Assert-Throws '2.0.0' (Write-Log "## 2.0.0`n`nA.`n`n## 2.0.0`n`nB.`n") '*more than one section*'
    # The repository's own changelog has a section for the workspace version.
    $toml = Get-Content (Join-Path $PSScriptRoot '..\Cargo.toml') -Raw
    $package = [regex]::Match($toml, '(?ms)^\[workspace\.package\][^\S\r\n]*\r?\n(.*?)(?=^\[|\z)')
    $version = [regex]::Match($package.Groups[1].Value, '(?m)^\s*version\s*=\s*"([^"]+)"').Groups[1].Value
    if (!(& $script -Version $version)) { throw "CHANGELOG.md has no notes for $version." }
    $setup = Get-Content (Join-Path $PSScriptRoot '..\installer\mdfan.iss') -Raw
    $fallback = [regex]::Match($setup, '(?m)^\s*#define AppVersion "([^"]+)"').Groups[1].Value
    if ($fallback -cne $version) { throw "Installer fallback '$fallback' differs from workspace '$version'." }
    $body = "### Changes`n`n- Faster graphs.`n- 0 °C."
    $log = Write-Log "## 1.0.0`n$body`n## 0.9.0`nOld."
    $hub = & "$PSScriptRoot/write-hub-notes.ps1" -Version 1.0.0 -Dist $dir -Path $log
    if ($hub.Notes -cne 'Faster graphs.' -or $hub.NotesFile -cne 'release-notes-1.0.0.md' -or
        [IO.File]::ReadAllText((Join-Path $dir $hub.NotesFile)) -cne $body) { throw 'Incorrect Hub notes' }
    $log = Write-Log ("## 1.0.0`n" + ('°' * 32769))
    try {
        & "$PSScriptRoot/write-hub-notes.ps1" -Version 1.0.0 -Dist $dir -Path $log
        throw 'Oversized Hub notes accepted'
    } catch { if ($_.Exception.Message -notlike '*exceed 64 KiB*') { throw } }
    'Changelog tests passed.'
} finally {
    Remove-Item -LiteralPath $dir -Recurse -Force
}
