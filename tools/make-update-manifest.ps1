# Writes the format-1 update manifest for a built mdfan installer.
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$')]
    [string]$Version,
    [string]$Setup,
    [string]$Out
)

$ErrorActionPreference = 'Stop'
$asset = "mdfan-setup-$Version.exe"
$dist = Join-Path (Split-Path -Parent $PSScriptRoot) 'installer/dist'
if (-not $Setup) { $Setup = Join-Path $dist $asset }
$file = Get-Item -LiteralPath $Setup
if ($file.PSIsContainer -or $file.Name -cne $asset -or $file.Length -le 0 -or $file.Length -gt 128MB) {
    throw "Expected a nonempty $asset no larger than 128 MiB."
}
if (-not $Out) { $Out = Join-Path $file.DirectoryName 'mdfan-update.txt' }
$sha = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
$lines = @(
    'manifest: 1'
    "version: $Version"
    "notes: mdfan $Version for Windows."
    "windows-x86_64.asset: $asset"
    "windows-x86_64.url: https://github.com/Kaan88/mdfan/releases/download/v$Version/$asset"
    "windows-x86_64.sha256: $sha"
    "windows-x86_64.size: $($file.Length)"
)
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
[IO.File]::WriteAllText($destination, ($lines -join "`n") + "`n", [Text.UTF8Encoding]::new($false))
Write-Host "Manifest: $destination"
