# Provides the verified PawnIO installer that Setup bundles, and prints its path.
#
#   ./tools/get-pawnio.ps1 [-Config installer\pawnio.ini] [-Cache installer\cache] [-Offline]
#
# Reuses installer\cache\PawnIO_setup-<version>.exe when its size and SHA-256 match
# installer\pawnio.ini; otherwise downloads the pinned URL and checks the download the same way.
# A mismatch deletes the bad file and fails. -Offline never downloads. Nothing is executed.
param(
    [string]$Config = (Join-Path (Split-Path -Parent $PSScriptRoot) 'installer\pawnio.ini'),
    [string]$Cache = (Join-Path (Split-Path -Parent $PSScriptRoot) 'installer\cache'),
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'

# installer\pawnio.ini: one [PawnIO] section of Key=Value lines; ';' starts a comment line.
$pin = @{}
$section = ''
foreach ($line in [IO.File]::ReadAllLines($Config)) {
    $line = $line.Trim()
    if ($line -eq '' -or $line.StartsWith(';')) { continue }
    if ($line -match '^\[(.+)\]$') { $section = $Matches[1]; continue }
    if ($section -eq 'PawnIO' -and $line -match '^([A-Za-z0-9]+)\s*=\s*(.*)$') { $pin[$Matches[1]] = $Matches[2].Trim() }
}
$versionPattern = '^\d{1,5}(\.\d{1,5}){0,3}$'
if ($pin['Version'] -notmatch $versionPattern -or $pin['UpgradesFrom'] -notmatch $versionPattern) {
    throw "$Config needs numeric Version and UpgradesFrom values"
}
if ($pin['Url'] -notmatch '^https://\S+$') { throw "$Config needs an https Url" }
if ($pin['Sha256'] -notmatch '^[0-9A-Fa-f]{64}$') { throw "$Config needs a 64-digit hex Sha256" }
if ($pin['Size'] -notmatch '^[1-9]\d{0,9}$') { throw "$Config needs a positive Size in bytes" }
$size = [long]$pin['Size']

# Why the file is not the pinned installer, or $null when it is.
function Get-Mismatch([string]$path) {
    $length = (Get-Item -LiteralPath $path).Length
    if ($length -ne $size) { return "size $length bytes, expected $size" }
    $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    if ($hash -ne $pin['Sha256']) { return "SHA-256 $hash, expected $($pin['Sha256'].ToUpperInvariant())" }
    $null
}

$target = Join-Path $Cache "PawnIO_setup-$($pin['Version']).exe"
if (Test-Path -LiteralPath $target) {
    $why = Get-Mismatch $target
    if (!$why) { return $target }
    Write-Warning "Discarding cached $target ($why)."
    Remove-Item -LiteralPath $target
}
if ($Offline) { throw "-Offline: no verified PawnIO installer at $target. Run once without -Offline." }

New-Item -ItemType Directory -Force -Path $Cache | Out-Null
$partial = "$target.download"
if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
# Windows PowerShell 5.1 may default to TLS 1.0, which GitHub refuses.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
Write-Host "Downloading PawnIO $($pin['Version']) from $($pin['Url'])"
Invoke-WebRequest -Uri $pin['Url'] -OutFile $partial -UseBasicParsing
$why = Get-Mismatch $partial
if ($why) {
    Remove-Item -LiteralPath $partial
    throw "Downloaded PawnIO installer does not match $Config ($why)"
}
Move-Item -LiteralPath $partial -Destination $target
$target
