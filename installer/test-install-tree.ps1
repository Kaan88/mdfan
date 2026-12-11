# Offline policy tests with synthetic Windows security descriptors.
. "$PSScriptRoot\check-install-tree.ps1"
function Test-Policy([string]$sddl, [bool]$allowed, [bool]$ancestor = $false) {
    $sd = [Security.AccessControl.RawSecurityDescriptor]::new($sddl)
    try { Assert-ProtectedAcl $sd 'test' $ancestor; $passed = $true }
    catch { $passed = $false }
    if ($passed -ne $allowed) { throw ('Unexpected permission result for ' + $sddl) }
}
Test-Policy 'O:BAD:(A;;FA;;;BA)(A;;FRFX;;;BU)' $true
Test-Policy 'O:BUD:(A;;FR;;;BU)' $false
Test-Policy 'O:BAD:(A;;FW;;;AU)' $false
Test-Policy 'O:BAD:(A;;WD;;;BU)' $false
Test-Policy 'O:BAD:(A;;0x40;;;BU)' $false $true
Test-Policy 'O:BAD:(A;;0x04;;;BU)' $true $true
Test-Policy 'O:BAD:(A;OIIO;FW;;;BU)' $false
