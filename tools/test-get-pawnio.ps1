# Exercises tools/get-pawnio.ps1 against a synthetic pin and a fake download. No network access.
$ErrorActionPreference = 'Stop'
$dir = Join-Path ([IO.Path]::GetTempPath()) ("pawnio-test-" + [guid]::NewGuid())
$cache = Join-Path $dir 'cache'
$config = Join-Path $dir 'pawnio.ini'
$good = [Text.Encoding]::ASCII.GetBytes('pinned installer bytes')
$hash = [BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($good)).Replace('-', '')
# Read through the caller's scope from inside get-pawnio.ps1, so a table rather than $script:.
$fake = @{ Served = $good; Downloads = 0 }
# Shadows the cmdlet inside get-pawnio.ps1: "downloads" whatever $fake.Served holds.
function Invoke-WebRequest($Uri, $OutFile, [switch]$UseBasicParsing) {
    if ($Uri -cne 'https://example.invalid/PawnIO_setup.exe') { throw "Unexpected URL $Uri" }
    $fake.Downloads++
    [IO.File]::WriteAllBytes($OutFile, $fake.Served)
}
function Write-Pin([string]$sha256, [long]$size) {
    [IO.File]::WriteAllLines($config, @('; test', '[PawnIO]', 'Version=2.2.0', 'UpgradesFrom=2.1.0',
        'Url=https://example.invalid/PawnIO_setup.exe', "Size=$size", "Sha256=$sha256"))
}
function Assert-Fails([string]$expect, [hashtable]$arguments) {
    try { & "$PSScriptRoot/get-pawnio.ps1" @arguments | Out-Null; $failed = $null }
    catch { $failed = $_.Exception.Message }
    if (!$failed -or $failed -notlike "*$expect*") { throw "Expected a failure containing '$expect', got '$failed'" }
}
try {
    New-Item -ItemType Directory -Path $dir | Out-Null
    $arguments = @{ Config = $config; Cache = $cache }
    $target = Join-Path $cache 'PawnIO_setup-2.2.0.exe'
    Write-Pin $hash $good.Length

    # Offline with nothing cached refuses instead of downloading.
    Assert-Fails 'no verified PawnIO installer' @{ Config = $config; Cache = $cache; Offline = $true }
    if ($fake.Downloads) { throw 'Offline downloaded' }

    # A matching download lands in the cache; the next run reuses it without downloading.
    $path = & "$PSScriptRoot/get-pawnio.ps1" @arguments
    if ($path -cne $target -or $fake.Downloads -ne 1) { throw "Unexpected first result $path / $($fake.Downloads)" }
    $path = & "$PSScriptRoot/get-pawnio.ps1" @arguments -Offline
    if ($path -cne $target -or $fake.Downloads -ne 1) { throw 'Verified cache was not reused' }

    # A tampered cache is discarded; a download with the right size but wrong hash fails the build.
    $fake.Served = [Text.Encoding]::ASCII.GetBytes('PINNED INSTALLER BYTES')
    [IO.File]::WriteAllBytes($target, $fake.Served)
    Assert-Fails 'does not match' $arguments
    if ($fake.Downloads -ne 2 -or (Test-Path -LiteralPath $target) -or (Get-ChildItem -LiteralPath $cache).Count) {
        throw 'A mismatched file was kept'
    }

    # Wrong size fails before hashing.
    $fake.Served = [Text.Encoding]::ASCII.GetBytes('short')
    Assert-Fails 'size 5 bytes' $arguments

    # Malformed pins are refused.
    Write-Pin 'abc' $good.Length
    Assert-Fails 'Sha256' $arguments
    Write-Pin $hash 0
    Assert-Fails 'Size' $arguments
    Write-Host 'get-pawnio tests passed'
} finally {
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
}
