# Embedded in both Setup and the task installer. Run with native 64-bit Windows PowerShell.
$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'

function Assert-ProtectedAcl($descriptor, $path, $ancestor) {
    $trusted = @(
        'S-1-5-18', 'S-1-5-32-544',
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464' # TrustedInstaller
    )
    if ($descriptor.Owner.Value -notin $trusted -or $null -eq $descriptor.DiscretionaryAcl) {
        throw ('Unprotected owner or DACL on ' + $path)
    }
    # Generic all/write, WRITE_OWNER, WRITE_DAC, DELETE, attributes, delete-child and data.
    $writes = 0x500D0156
    if ($ancestor) {
        # Creating unrelated siblings on the volume does not permit replacing Program Files.
        $writes = 0x500D0150
    }
    foreach ($ace in $descriptor.DiscretionaryAcl) {
        if ($ace.AceQualifier -eq 'AccessDenied') { continue }
        if ($ace.SecurityIdentifier.Value -in $trusted) { continue }
        $inheritOnly = ([int]$ace.AceFlags -band [int][Security.AccessControl.AceFlags]::InheritOnly) -ne 0
        if ($inheritOnly -and ($ancestor -or $ace.SecurityIdentifier.Value -eq 'S-1-3-0')) { continue }
        if ($ace.AceQualifier -ne 'AccessAllowed' -or ($ace.AccessMask -band $writes) -ne 0) {
            throw ('Untrusted write access on ' + $path)
        }
    }
}

function Assert-ProtectedItem($item, $ancestor) {
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw ('Reparse point in installation path: ' + $item.FullName)
    }
    $bytes = $item.GetAccessControl().GetSecurityDescriptorBinaryForm()
    $descriptor = [Security.AccessControl.RawSecurityDescriptor]::new($bytes, 0)
    Assert-ProtectedAcl $descriptor $item.FullName $ancestor
}

# A file loaded by an elevated process, such as PawnIOLib.dll: the file and its folder must be
# protected like the installation, and every folder above them like the Program Files ancestors.
function Assert-ProtectedFile([string]$path) {
    $file = [IO.FileInfo]::new($path)
    if (-not $file.Exists -or -not [IO.Path]::IsPathRooted($path)) { throw ('Missing file: ' + $path) }
    Assert-ProtectedItem $file $false
    $ancestor = $false
    for ($dir = $file.Directory; $null -ne $dir; $dir = $dir.Parent) {
        Assert-ProtectedItem $dir $ancestor
        $ancestor = $true
    }
}

function Get-ProtectedEnginePath {
    $programs = [IO.DirectoryInfo]::new([Environment]::GetFolderPath('ProgramFiles'))
    $parents = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    for ($dir = $programs; $null -ne $dir; $dir = $dir.Parent) { $parents.Push($dir) }
    foreach ($dir in $parents) { Assert-ProtectedItem $dir ($dir.FullName -ne $programs.FullName) }
    $install = [IO.DirectoryInfo]::new([IO.Path]::Combine($programs.FullName, 'mdfan'))
    # Enumerating the parent distinguishes a missing install from access denied or a broken link.
    foreach ($existing in $programs.GetFileSystemInfos('mdfan')) {
        Assert-ProtectedItem $existing $false
        foreach ($entry in $existing.GetFileSystemInfos()) { Assert-ProtectedItem $entry $false }
    }
    [IO.Path]::Combine($install.FullName, 'mdfan-engine.exe')
}
