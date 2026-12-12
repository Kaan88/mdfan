# Builds the mdfan programs and the Windows installer in one go.
#
#   powershell -ExecutionPolicy Bypass -File tools\build-installer.ps1
#
# 1. Builds the three programs with cargo (release profile, the workspace defaults).
# 2. Reads the version from [workspace.package] in the root Cargo.toml (-AppVersion overrides).
# 3. Provides the PawnIO installer pinned in installer\pawnio.ini (tools\get-pawnio.ps1: cached in
#    installer\cache or downloaded, and its size and SHA-256 verified; a mismatch stops the build).
# 4. Compiles installer\mdfan.iss with Inno Setup 6 (ISCC), passing it as /DAppVersion.
# 5. Prints the path of the finished setup exe, installer\dist\mdfan-setup-<version>.exe.
#
# Nothing here runs the produced setup, the PawnIO installer or any mdfan program: compiling is all
# it does. -Offline builds with cargo --offline and uses only an already verified PawnIO download.
param(
    [string]$AppVersion,
    [switch]$Offline,
    [string]$Iscc = 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

# 1. The programs: the window, the engine, the diagnostic CLI.
Push-Location $root
try {
    $buildArgs = @('build', '--release', '--locked', '--message-format=json-render-diagnostics')
    if ($Offline) { $buildArgs += '--offline' }
    $artifacts = @{}
    cargo @buildArgs | ForEach-Object {
        $message = $_ | ConvertFrom-Json
        if ($message.reason -eq 'compiler-artifact' -and $message.executable -and $message.target.kind -contains 'bin') {
            $artifacts[$message.target.name] = $message.executable
        }
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }

    # 2. The version.
    if (-not $AppVersion) {
        $inWorkspacePackage = $false
        foreach ($line in Get-Content "$root\Cargo.toml") {
            if ($line -match '^\[') { $inWorkspacePackage = ($line -match '^\[workspace\.package\]'); continue }
            if ($inWorkspacePackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') { $AppVersion = $Matches[1]; break }
        }
        if (-not $AppVersion) { throw 'No version = "..." found under [workspace.package] in Cargo.toml' }
    }

    # 3. The bundled PawnIO installer, verified against installer\pawnio.ini.
    $pawnIo = & (Join-Path $PSScriptRoot 'get-pawnio.ps1') -Offline:$Offline
    if (!$pawnIo -or ![IO.File]::Exists($pawnIo)) { throw 'tools\get-pawnio.ps1 returned no installer path' }

    # 4. The installer.
    if (-not (Test-Path $Iscc)) { throw "ISCC.exe not found at $Iscc (install Inno Setup 6, or pass -Iscc <path>)" }
    $policy = [IO.File]::ReadAllText((Join-Path $root 'installer\check-install-tree.ps1'))
    $policy += "`nGet-ProtectedEnginePath"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($policy))
    foreach ($name in @('mdfan', 'mdfan-engine', 'fanctl-poc')) {
        $path = $artifacts[$name]
        if (!$path -or ![IO.File]::Exists($path)) { throw "Missing Cargo executable for $name" }
        $version = [Diagnostics.FileVersionInfo]::GetVersionInfo($path).ProductVersion
        if ($version -cne $AppVersion) { throw "$path embeds version '$version', expected '$AppVersion'" }
    }
    & $Iscc (Join-Path $root 'installer\mdfan.iss') "/DAppVersion=$AppVersion" "/DInstallCheck=$encoded" `
        "/DMdfanExe=$($artifacts['mdfan'])" "/DEngineExe=$($artifacts['mdfan-engine'])" "/DRecoveryExe=$($artifacts['fanctl-poc'])" `
        "/DPawnIoSetup=$pawnIo"
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

    # 5. The result. OutputDir in the .iss is relative to the .iss, so this is installer\dist.
    $output = Join-Path $root "installer\dist\mdfan-setup-$AppVersion.exe"
    if (-not (Test-Path $output)) { throw "ISCC reported success, but $output is missing" }
    Write-Host "`nInstaller: $output"
}
finally {
    Pop-Location
}
