$ErrorActionPreference = 'Stop'
function Resolve-TaskSid([string]$id) {
    if ($id -like 'S-1-*') { return $id }
    return [Security.Principal.NTAccount]::new($id).Translate([Security.Principal.SecurityIdentifier]).Value
}
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$root = $service.GetFolder('\')
try {
    $task = $root.GetTask('mdfan engine')
} catch {
    if ($_.Exception.GetBaseException().HResult -eq -2147024894) { 'missing'; exit 0 }
    throw
}
$d = $task.Definition
if ($d.Triggers.Count -ne 1 -or $d.Actions.Count -ne 1) { throw 'Unexpected task layout' }
$t = $d.Triggers.Item(1)
$a = $d.Actions.Item(1)
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$exe = [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'mdfan', 'mdfan-engine.exe')
if ($t.Type -ne 9 -or (Resolve-TaskSid $t.UserId) -ne $me -or
    (Resolve-TaskSid $d.Principal.UserId) -ne $me -or $d.Principal.LogonType -ne 3 -or
    $d.Principal.RunLevel -ne 1 -or $a.Type -ne 0 -or $a.Path.Trim('"') -ne $exe -or $a.Arguments) {
    throw 'Unexpected task owner or action'
}
# Older installs had no sign-in toggle. Recognize a disabled task only after
# validating the same account and protected action; Setup migrates it to Off.
if (!$task.Enabled -or !$t.Enabled) { 'off' }
elseif (!$t.Delay) { '0' }
else { [Xml.XmlConvert]::ToTimeSpan($t.Delay).TotalSeconds.ToString([Globalization.CultureInfo]::InvariantCulture) }
