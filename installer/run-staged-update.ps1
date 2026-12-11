$ErrorActionPreference='Stop'
$PSModuleAutoLoadingPreference='None'
$path=$env:MDFAN_VERIFIED_SETUP
$dir=[IO.Path]::GetDirectoryName($path)
try {
    $info=[Diagnostics.ProcessStartInfo]::new($path,$env:MDFAN_SETUP_ARGS)
    $info.WorkingDirectory=$dir
    $info.UseShellExecute=$false
    $process=[Diagnostics.Process]::Start($info)
    [Console]::WriteLine('started')
    $process.WaitForExit()
} finally {
    [IO.File]::Delete($path)
    [IO.Directory]::Delete($dir)
}