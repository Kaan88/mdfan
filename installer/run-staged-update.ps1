$ErrorActionPreference='Stop'
$PSModuleAutoLoadingPreference='None'
$path=$env:MDFAN_VERIFIED_SETUP
$dir=[IO.Path]::GetDirectoryName($path)
# Setup's exit code; stays empty when it could not be started or waited for.
$code=''
try {
    $info=[Diagnostics.ProcessStartInfo]::new($path,$env:MDFAN_SETUP_ARGS)
    $info.WorkingDirectory=$dir
    $info.UseShellExecute=$false
    $process=[Diagnostics.Process]::Start($info)
    [Console]::WriteLine('started')
    $process.WaitForExit()
    $code=[string]$process.ExitCode
} finally {
    try {
        [IO.File]::Delete($path)
        [IO.Directory]::Delete($dir)
    } finally {
        # The editor has closed: the next window start reads this and reports a failure.
        if ($env:MDFAN_UPDATE_RESULT) {
            [IO.File]::WriteAllText($env:MDFAN_UPDATE_RESULT, "version=$($env:MDFAN_UPDATE_VERSION)`r`nexit=$code`r`nat=$([DateTime]::UtcNow.Ticks)`r`n")
        }
    }
}
