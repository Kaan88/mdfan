param([Parameter(Mandatory)][string]$Version, [string]$Path = (Join-Path $PSScriptRoot '..\CHANGELOG.md'))
# Prints the CHANGELOG.md section for $Version (the lines after its "## <version>" heading, up
# to the next "## " heading), trimmed. Fails when the section is missing or empty, so a release
# cannot go out without notes.
$ErrorActionPreference = 'Stop'
$lines = @(Get-Content -LiteralPath $Path -Encoding UTF8)
$heading = '^##\s+' + [regex]::Escape($Version) + '(\s|$)'
$start = -1
for ($i = 0; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match $heading) {
        if ($start -ge 0) { throw "CHANGELOG.md has more than one section for $Version." }
        $start = $i + 1
    }
}
if ($start -lt 0) { throw "CHANGELOG.md has no section for $Version. Add a '## $Version - <date>' section before tagging." }
$end = $lines.Count
for ($i = $start; $i -lt $lines.Count; $i++) {
    if ($lines[$i] -match '^##\s') { $end = $i; break }
}
$notes = if ($end -gt $start) { ($lines[$start..($end - 1)] -join "`n").Trim() } else { '' }
if (!$notes) { throw "The CHANGELOG.md section for $Version is empty." }
$notes
