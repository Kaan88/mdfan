# Exercises a retry against an in-memory draft. No network access.
$ErrorActionPreference = 'Stop'
$dist = Join-Path $PSScriptRoot ("release-test-" + [guid]::NewGuid())
$names = @('mdfan-setup-1.exe', 'mdfan-update.txt', 'hub.txt')
$release = @{ id=7; draft=$true; tag_name='v1'; upload_url='upload'; assets=@() }
$operations = [Collections.Generic.List[string]]::new()
function Invoke-RestMethod($Method, $Uri, $Headers, $ContentType, $Body, $InFile) {
    if (!$Method) { return $release }
    $operations.Add("$Method $Uri")
    switch ($Method) {
        Delete { $release.assets = @($release.assets | Where-Object url -ne $Uri) }
        Post {
            if (!$InFile) { throw 'Unexpected new draft' }
            $name = Split-Path -Leaf $InFile
            $release.assets += @{name=$name; state='uploaded'; digest=('sha256:'+(Get-FileHash $InFile).Hash); size=(Get-Item $InFile).Length; url=$name}
        }
        Patch { $release.draft = $false }
        default { throw "Unexpected $Method" }
    }
}
try {
    New-Item -ItemType Directory -Path $dist | Out-Null
    foreach ($name in $names) { [IO.File]::WriteAllText((Join-Path $dist $name), $name) }
    $first = $names[0]
    $release.assets = @(@{name=$first; url=$first; state='uploaded'; digest=('sha256:'+(Get-FileHash (Join-Path $dist $first)).Hash); size=$first.Length},
                        @{name=$names[1]; url=$names[1]; state='starter'; digest=''; size=0})
    $arguments = @{Version='1'; Tag='v1'; Releases='releases'; Headers=@{}; Dist=$dist}
    & "$PSScriptRoot/publish-release.ps1" @arguments
    if ($release.draft -or ($operations -join ',') -cne 'Delete mdfan-update.txt,Post upload?name=mdfan-update.txt,Post upload?name=hub.txt,Patch releases/7') { throw "Unexpected calls: $operations" }
    $operations.Clear()
    & "$PSScriptRoot/publish-release.ps1" @arguments
    if ($operations.Count) { throw 'Published retry made a change' }
} finally {
    foreach ($name in $names) { $path = Join-Path $dist $name; if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path } }
    if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist }
}
