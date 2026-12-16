# Exercises retries against an in-memory release. No network access.
$ErrorActionPreference = 'Stop'
$dist = Join-Path $PSScriptRoot ("release-test-" + [guid]::NewGuid())
$operations = [Collections.Generic.List[string]]::new()
$fakeRelease = $null
function Invoke-RestMethod($Method, $Uri, $Headers, $ContentType, $Body, $InFile) {
    if (!$Method) { return $fakeRelease }
    $operations.Add("$Method $Uri")
    switch ($Method) {
        Delete { $fakeRelease.assets = @($fakeRelease.assets | Where-Object url -ne $Uri) }
        Post {
            if (!$InFile) { throw 'Unexpected new draft' }
            $leaf = Split-Path -Leaf $InFile
            $fakeRelease.assets += @{name=$leaf; state='uploaded'; digest=('sha256:'+(Get-FileHash $InFile).Hash); size=(Get-Item $InFile).Length; url=$leaf}
        }
        Patch {
            $operations[$operations.Count - 1] += " $Body"
            foreach ($property in (ConvertFrom-Json $Body).PSObject.Properties) { $fakeRelease[$property.Name] = $property.Value }
        }
        default { throw "Unexpected $Method" }
    }
}
function Reset-Release($Version, [bool]$Draft, [bool]$Prerelease) {
    $names = @("mdfan-setup-$Version.exe", 'mdfan-update.txt', "release-notes-$Version.md", 'hub.txt')
    Get-ChildItem -LiteralPath $dist | Remove-Item
    foreach ($name in $names) { [IO.File]::WriteAllText((Join-Path $dist $name), $name) }
    $first = $names[0]
    $script:fakeRelease = @{ id=7; draft=$Draft; prerelease=$Prerelease; tag_name="v$Version"; upload_url='upload'; assets=@(
        @{name=$first; url=$first; state='uploaded'; digest=('sha256:'+(Get-FileHash (Join-Path $dist $first)).Hash); size=$first.Length},
        @{name=$names[1]; url=$names[1]; state='starter'; digest=''; size=0}) }
    $operations.Clear()
    @{Version=$Version; Tag="v$Version"; Releases='releases'; Headers=@{}; Dist=$dist}
}
function Assert-Calls($Expected) {
    if (($operations -join ',') -cne ($Expected -join ',')) { throw "Unexpected calls: $($operations -join ',')" }
}
function Expected-Uploads($Version) {
    @('Delete mdfan-update.txt', 'Post upload?name=mdfan-update.txt', "Post upload?name=release-notes-$Version.md", 'Post upload?name=hub.txt')
}
try {
    New-Item -ItemType Directory -Path $dist | Out-Null

    # A draft whose prerelease flag already matches is resumed and published unchanged.
    $arguments = Reset-Release '1' $true $false
    & "$PSScriptRoot/publish-release.ps1" @arguments
    if ($fakeRelease.draft -or $fakeRelease.prerelease) { throw 'Matching draft was not published as a release' }
    Assert-Calls ((Expected-Uploads '1') + 'Patch releases/7 {"draft":false}')
    $operations.Clear()
    & "$PSScriptRoot/publish-release.ps1" @arguments
    if ($operations.Count) { throw 'Published retry made a change' }

    # A draft with the wrong flag is corrected before any upload, in both directions.
    foreach ($case in @(@{Version='1'; Flag=$true}, @{Version='1.0.0-rc.1'; Flag=$false})) {
        $arguments = Reset-Release $case.Version $true $case.Flag
        & "$PSScriptRoot/publish-release.ps1" @arguments 6>$null
        $want = !$case.Flag
        if ($fakeRelease.draft -or $fakeRelease.prerelease -ne $want) { throw "Draft for $($case.Version) was not corrected" }
        Assert-Calls (@("Patch releases/7 {`"prerelease`":$("$want".ToLowerInvariant())}") + (Expected-Uploads $case.Version) + 'Patch releases/7 {"draft":false}')
    }

    # A published release with the wrong flag is refused without any change.
    $arguments = Reset-Release '1.0.0-rc.1' $false $false
    $failure = $null
    try { & "$PSScriptRoot/publish-release.ps1" @arguments } catch { $failure = $_.Exception.Message }
    if ($failure -cne 'Published release v1.0.0-rc.1 differs at prerelease flag.') { throw "Unexpected result: $failure" }
    if ($operations.Count -or $fakeRelease.prerelease) { throw 'Published release was changed' }
} finally {
    if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse }
}
'Release retry tests passed.'
