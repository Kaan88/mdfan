param([Parameter(Mandatory)][string]$Version, [Parameter(Mandatory)][string]$Tag,
      [Parameter(Mandatory)][string]$Releases, [Parameter(Mandatory)][hashtable]$Headers,
      [string]$Dist = 'installer/dist', [string]$Notes = '')
$ErrorActionPreference = 'Stop'
$tagMatches = @()
for ($page = 1; ; $page++) {
    $batch = @(Invoke-RestMethod -Uri "${Releases}?per_page=100&page=$page" -Headers $Headers | ForEach-Object { $_ })
    $tagMatches += @($batch | Where-Object tag_name -ceq $Tag)
    if ($batch.Count -lt 100) { break }
}
if ($tagMatches.Count -gt 1) { throw "Multiple releases have tag $Tag." }
$release = $tagMatches | Select-Object -First 1
$prerelease = $Version.Contains('-')
$text = if ($Notes.Trim()) { $Notes.Trim() } else { "mdfan $Version for Windows." }
if (!$release) {
    $body = @{ tag_name=$Tag; name=$Tag; body=$text; draft=$true; prerelease=$prerelease } | ConvertTo-Json
    $release = Invoke-RestMethod -Method Post -Uri $Releases -Headers $Headers -ContentType 'application/json; charset=utf-8' -Body $body
} elseif ([bool]$release.prerelease -ne $prerelease) {
    if (!$release.draft) { throw "Published release $Tag differs at prerelease flag." }
    Write-Host "Setting prerelease=$prerelease on draft $Tag."
    $body = @{ prerelease=$prerelease } | ConvertTo-Json -Compress
    Invoke-RestMethod -Method Patch -Uri "$Releases/$($release.id)" -Headers $Headers -ContentType 'application/json' -Body $body | Out-Null
}
if ($release.draft -and $Notes.Trim() -and $release.body -cne $text) {
    # A resumed draft gets the current notes; a published release keeps its own.
    Write-Host "Updating the notes on draft $Tag."
    $body = @{ body=$text } | ConvertTo-Json -Compress
    Invoke-RestMethod -Method Patch -Uri "$Releases/$($release.id)" -Headers $Headers -ContentType 'application/json; charset=utf-8' -Body $body | Out-Null
}
$upload = $release.upload_url -replace '\{.*$', ''
$assets = @("mdfan-setup-$Version.exe", 'mdfan-update.txt', "release-notes-$Version.md", 'hub.txt')
function Test-Asset($Remote, $Digest, $Size) {
    $Remote -and $Remote.state -eq 'uploaded' -and $Remote.digest -eq $Digest -and $Remote.size -eq $Size
}
$expected = @{}
foreach ($name in $assets) {
    $path = Join-Path $Dist $name
    $size = (Get-Item -LiteralPath $path).Length
    $digest = 'sha256:' + (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    $expected[$name] = @{ Digest=$digest; Size=$size }
    $remote = $release.assets | Where-Object name -ceq $name
    if (Test-Asset $remote $digest $size) { continue }
    if (!$release.draft) { throw "Published release $Tag differs at $name." }
    if ($remote) { Invoke-RestMethod -Method Delete -Uri $remote.url -Headers $Headers | Out-Null }
    $uri = "${upload}?name=$([uri]::EscapeDataString($name))"
    Invoke-RestMethod -Method Post -Uri $uri -Headers $Headers -ContentType 'application/octet-stream' -InFile $path | Out-Null
}
$verified = Invoke-RestMethod -Uri "$Releases/$($release.id)" -Headers $Headers
foreach ($name in $assets) {
    $remote = $verified.assets | Where-Object name -ceq $name
    if (!(Test-Asset $remote $expected[$name].Digest $expected[$name].Size)) { throw "Asset verification failed for $name." }
}
if ($verified.tag_name -cne $Tag) { throw 'Release tag changed before publication.' }
if ([bool]$verified.prerelease -ne $prerelease) { throw 'Release prerelease flag changed before publication.' }
if ($verified.draft) {
    Invoke-RestMethod -Method Patch -Uri "$Releases/$($release.id)" -Headers $Headers -ContentType 'application/json' -Body '{"draft":false}' | Out-Null
}
