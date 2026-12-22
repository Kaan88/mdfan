; Inno Setup 6 script for mdfan, compiled by tools\build-installer.ps1:
;
;   ISCC installer\mdfan.iss /DAppVersion=<version>
;
; Paths are relative to this file's folder. Compiling runs none of the programs: the engine's
; install / stop / uninstall commands and the bundled PawnIO installer below are executed by
; Setup and Uninstall only.

#define AppName "mdfan"
#define AppPublisher "Kaan88"
#define AppUrl "https://github.com/Kaan88/mdfan"
; The only accepted destination, used by DefaultDirName and by every Setup and Uninstall check.
; Pascal strings in [Code] are literal: one backslash is one path separator.
#define InstallDir "{autopf}\mdfan"
; Where the PawnIO installer records itself (64-bit registry view); the engine reads the same
; key (crates/fanctl-hw/src/pawnio.rs).
#define PawnIoKey "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO"

; The bundled PawnIO installer: version, upgrade floor and hash come from pawnio.ini, the one
; place they are defined. tools\build-installer.ps1 passes the verified download as /DPawnIoSetup.
#define PawnIoIni AddBackslash(SourcePath) + "pawnio.ini"
#define PawnIoVersion ReadIni(PawnIoIni, "PawnIO", "Version", "")
#define PawnIoUpgradesFrom ReadIni(PawnIoIni, "PawnIO", "UpgradesFrom", "")
#define PawnIoSha256 LowerCase(ReadIni(PawnIoIni, "PawnIO", "Sha256", ""))
#if PawnIoVersion == "" || PawnIoUpgradesFrom == "" || Len(PawnIoSha256) != 64
  #error installer\pawnio.ini needs Version, UpgradesFrom and Sha256 in its [PawnIO] section.
#endif
#ifndef PawnIoSetup
  #error Missing the verified PawnIO installer. Use tools/build-installer.ps1.
#endif
#if !FileExists(PawnIoSetup)
  #error The PawnIO installer passed as /DPawnIoSetup does not exist.
#endif
#if LowerCase(GetSHA256OfFile(PawnIoSetup)) != PawnIoSha256
  #error The PawnIO installer passed as /DPawnIoSetup does not match the Sha256 in installer\pawnio.ini.
#endif

#ifndef AppVersion
  ; Fallback for compiling by hand; tools\build-installer.ps1 always passes /DAppVersion.
  #define AppVersion "0.5.0-rc.1"
#endif

; Where the built window exe comes from. /DMdfanExe=<path> swaps in a stand-in, so the script
; can be compile-checked while the window itself is not building.
#ifndef MdfanExe
  #error Missing Cargo executable paths. Use tools/build-installer.ps1.
#endif

; The recovery tool's hash, for the copy Setup stages when the installed one is missing.
#ifndef RecoveryExe
  #error Missing Cargo executable paths. Use tools/build-installer.ps1.
#endif
#define RecoverySha256 LowerCase(GetSHA256OfFile(RecoveryExe))

#ifndef InstallCheck
  #error Compile with tools/build-installer.ps1 to embed the installation ACL policy.
#endif

[Setup]
AppId={{F5D2FACA-CB5A-4FD8-ADC5-22D9113A56CD}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}
; Program Files: the engine runs elevated from here, so this must be a folder only
; administrators can change.
DefaultDirName={#InstallDir}
DisableDirPage=yes
UsePreviousAppDir=no
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
SetupIconFile=..\assets\logo\mdfan.ico
UninstallDisplayIcon={app}\mdfan.ico
LicenseFile=..\LICENSE
OutputDir=dist
OutputBaseFilename=mdfan-setup-{#AppVersion}
; On upgrades Restart Manager closes a running mdfan.exe window; the engine is stopped earlier,
; in PrepareToInstall below.
CloseApplications=yes
; Cover the whole installation, including after the updating window has exited.
SetupMutex=Global\mdfan-setup
DisableStartupPrompt=yes
; Always keep a log. An update's is copied beside the programs at the end (DeinitializeSetup),
; because it is in the update's staging folder (/LOG there, or TEMP for an older updater), which
; is removed after Setup exits.
SetupLogging=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Extracted on demand by PrepareToInstall, never installed or uninstalled with mdfan (other
; programs use PawnIO too). First in the list so extracting it decompresses nothing else.
Source: "{#PawnIoSetup}"; DestName: "PawnIO_setup.exe"; Flags: dontcopy noencryption
; The recovery tool again, extracted on demand by PrepareToInstall only when a hand-back record
; is outstanding and the installed copy is missing.
Source: "{#RecoveryExe}"; DestName: "fanctl-poc-recovery.exe"; Flags: dontcopy noencryption
Source: "{#MdfanExe}"; DestDir: "{app}"; DestName: "mdfan.exe"; Flags: ignoreversion
Source: "{#EngineExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RecoveryExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\logo\mdfan.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[UninstallDelete]
; Written by the standalone updater's waiter after Setup exits.
Type: files; Name: "{app}\update-result.txt"
; Setup's log of the last update, and whether it could reopen the window (mdfan.exe
; --relaunch-unelevated, or Setup when that could not run).
Type: files; Name: "{app}\update-setup.log"
Type: files; Name: "{app}\update-relaunch.txt"
Type: files; Name: "{app}\update-relaunch.txt.tmp"
; Written by the window's PawnIO install helper (mdfan.exe --install-pawnio).
Type: files; Name: "{app}\pawnio-result.txt"
; Staged by PrepareToInstall and deleted after it ran; listed in case Setup was interrupted.
Type: files; Name: "{app}\PawnIO_setup.exe"
Type: files; Name: "{app}\fanctl-poc-recovery.exe"

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\mdfan.exe"; IconFilename: "{app}\mdfan.ico"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\mdfan.exe"; IconFilename: "{app}\mdfan.ico"; Tasks: desktopicon

[Run]
; The Finished-page checkbox, launching as the original (normally unelevated) user.
Filename: "{app}\mdfan.exe"; Description: "Open mdfan"; Flags: postinstall nowait runasoriginaluser skipifsilent; Check: OfferWindow

[Messages]
; The extra line: mdfan refuses to fight Fan Control, so the old controller has to go first.
FinishedLabel=Setup has finished installing [name] on your computer.%n%nmdfan stays paused while Fan Control is running, so exit Fan Control and remove it from your startup programs before using mdfan.
FinishedLabelNoIcons=Setup has finished installing [name] on your computer.%n%nmdfan stays paused while Fan Control is running, so exit Fan Control and remove it from your startup programs before using mdfan.

[Code]
var
  StartupFailed: Boolean;
  // PrepareToInstall verified that only administrators can change the installation folder.
  TreeTrusted: Boolean;
  Maintenance: THandle;
  // The PawnIO installer exited with ERROR_SUCCESS_REBOOT_REQUIRED.
  PawnIoRestart: Boolean;

function CreateMaintenanceMutex(Attributes: THandle; InitialOwner: Integer; Name: String): THandle;
  external 'CreateMutexW@kernel32.dll stdcall';
function CloseMaintenanceMutex(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';
function OpenWriterMutex(DesiredAccess: Cardinal; InheritHandle: Integer; Name: String): THandle;
  external 'OpenMutexW@kernel32.dll stdcall';
function ParseDescriptor(Sddl: String; Revision: Cardinal; var Descriptor: THandle; Size: THandle): Boolean;
  external 'ConvertStringSecurityDescriptorToSecurityDescriptorW@advapi32.dll stdcall';
function SetObjectSecurity(Handle: THandle; Information: Cardinal; Descriptor: THandle): Boolean;
  external 'SetKernelObjectSecurity@advapi32.dll stdcall';
function FreeDescriptor(Memory: THandle): THandle;
  external 'LocalFree@kernel32.dll stdcall';

// The barrier gets the security the engine gives its machine-wide objects (object_security.rs):
// owner Administrators, full access for SYSTEM and Administrators only, so no other program can
// open or hold it, and the engine recognises it as an administrator's. A name that already exists
// is refused; if no Setup or mdfan update is running, a non-administrator program holds it.
function BeginMaintenance(): Boolean;
var
  Descriptor: THandle;
begin
  Maintenance := CreateMaintenanceMutex(0, 0, 'Global\mdfan-file-maintenance');
  Result := (Maintenance <> 0) and (DLLGetLastError <> 183);
  if Result then begin
    Descriptor := 0;
    // 1 = SDDL_REVISION_1; 5 = OWNER_ and DACL_SECURITY_INFORMATION.
    Result := ParseDescriptor('O:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)', 1, Descriptor, 0)
      and SetObjectSecurity(Maintenance, 5, Descriptor);
    if Descriptor <> 0 then FreeDescriptor(Descriptor);
    if not Result then Log('Setup could not secure its maintenance lock.');
  end;
  if not Result and (Maintenance <> 0) then begin
    CloseMaintenanceMutex(Maintenance);
    Maintenance := 0;
  end;
end;

procedure EndMaintenance();
begin
  if Maintenance <> 0 then begin
    CloseMaintenanceMutex(Maintenance);
    Maintenance := 0;
  end;
end;

function GetCustomSetupExitCode(): Integer;
begin
  if StartupFailed then Result := 1 else Result := 0;
end;

// The engine and its log, for the messages below.
function EngineExe: String;
begin
  Result := ExpandConstant('{app}\mdfan-engine.exe');
end;

function EngineLog: String;
begin
  Result := ExpandConstant('{localappdata}\mdfan\engine.log');
end;

// Where Setup writes the output of the recovery tool it runs (RepairHandBack).
function RecoveryLog: String;
begin
  Result := ExpandConstant('{localappdata}\mdfan\setup-recovery.log');
end;

function IsUpdate: Boolean;
var
  I: Integer;
begin
  Result := True;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/UPDATE') = 0 then
      Exit;
  Result := False;
end;

function OfferWindow: Boolean;
begin
  Result := not IsUpdate and not StartupFailed;
end;

// The fixed Program Files destination. Both Setup and Uninstall compare {app} with this.
function InstallDirMatches(): Boolean;
begin
  Result := CompareText(ExpandConstant('{app}'), ExpandConstant('{#InstallDir}')) = 0;
end;

// Setup runs in 64-bit mode, so {sys} is the native System32 and its PowerShell is 64-bit.
function TrustedInstallTree(): Boolean;
var
  ResultCode: Integer;
begin
  Result := InstallDirMatches()
    and Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
             '-NoProfile -NonInteractive -EncodedCommand {#InstallCheck}', ExpandConstant('{sys}'),
             SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
end;

// A running engine records the headers it controls, so check this only after it stopped.
function PendingHandBack(): Boolean;
var
  Pending: Cardinal;
begin
  Result := RegValueExists(HKLM64, 'SOFTWARE\mdfan', 'PendingHeaders') and
    ((not RegQueryDWordValue(HKLM64, 'SOFTWARE\mdfan', 'PendingHeaders', Pending)) or (Pending <> 0));
end;

function PendingGpu(): Boolean;
begin
  Result := RegValueExists(HKLM64, 'SOFTWARE\mdfan\NvidiaRecovery', 'PendingV1');
end;

function GpuRecoveryMessage(): String;
begin
  Result := 'NVIDIA automatic fan control is unconfirmed. Restart Windows, then try again.';
end;

// An unreadable lease counts as held.
function LeaseIdle(Name: String): Boolean;
var
  Handle: THandle;
begin
  Handle := OpenWriterMutex($00100000, 0, Name); // SYNCHRONIZE
  if Handle <> 0 then begin
    CloseMaintenanceMutex(Handle);
    Result := False;
  end else
    Result := DLLGetLastError = 2; // ERROR_FILE_NOT_FOUND
end;

// Check both leases even on the repair path, where stop can return failure.
function WriterIdle(): Boolean;
begin
  Result := LeaseIdle('Global\mdfan-engine-supervisor') and LeaseIdle('Global\mdfan-hardware-writer');
  if Result and (FindWindowByClassName('mdfan-engine') <> 0) then
    Result := False;
end;

// Asks an installed engine to stop: it hands the fans back to the BIOS and exits. --quiet: exit
// code 0 when no engine runs afterwards and no hand-back record is outstanding, 1 otherwise.
// True when there is no installed engine to ask.
function StopEngine(): Boolean;
var
  ResultCode: Integer;
begin
  Result := (not FileExists(EngineExe))
    or (Exec(EngineExe, 'stop --quiet', ExpandConstant('{app}'), SW_HIDE,
             ewWaitUntilTerminated, ResultCode) and (ResultCode = 0));
end;

function StopFailedMessage: String;
begin
  Result := 'Setup could not stop the running mdfan engine, so it cannot replace the engine''s '
    + 'files. Exit mdfan-engine from its tray icon (or restart the computer), then run '
    + 'this setup again.';
end;

// Reads a version of one to four dot-separated decimal parts (each 0..65535, missing parts 0),
// as in PawnIO's DisplayVersion "2.2.0.0". Anything else is unreadable: False.
function ParseVersion(Text: String; var Version: Int64): Boolean;
var
  Parts: array of Integer;
  I, Count, Digits: Integer;
  C: Char;
begin
  Result := False;
  Text := Trim(Text);
  SetArrayLength(Parts, 4);
  for I := 0 to 3 do Parts[I] := 0;
  Count := 0;
  Digits := 0;
  for I := 1 to Length(Text) do begin
    C := Text[I];
    if C = '.' then begin
      if (Digits = 0) or (Count = 3) then Exit;
      Count := Count + 1;
      Digits := 0;
    end else if (C >= '0') and (C <= '9') then begin
      Digits := Digits + 1;
      if Digits > 5 then Exit;
      Parts[Count] := Parts[Count] * 10 + (Ord(C) - Ord('0'));
      if Parts[Count] > 65535 then Exit;
    end else
      Exit;
  end;
  if Digits = 0 then Exit;
  Version := PackVersionComponents(Parts[0], Parts[1], Parts[2], Parts[3]);
  Result := True;
end;

// What Setup does about the PawnIO driver: 'install' (missing), 'upgrade' (older than the
// bundled installer, but new enough for it to upgrade in place) or '' (leave it as it is).
// An unreadable installed version is never treated as old.
function PawnIoAction(): String;
var
  Installed: String;
  Have, Bundled, Floor: Int64;
begin
  Result := '';
  if not RegKeyExists(HKLM64, '{#PawnIoKey}') then begin
    Result := 'install';
    Exit;
  end;
  Installed := '';
  if not RegQueryStringValue(HKLM64, '{#PawnIoKey}', 'DisplayVersion', Installed) then
    Installed := '';
  if not ParseVersion(Installed, Have) then begin
    Log('PawnIO is installed, but its version "' + Installed + '" is unreadable. Leaving it as it is.');
    Exit;
  end;
  if not (ParseVersion('{#PawnIoVersion}', Bundled) and ParseVersion('{#PawnIoUpgradesFrom}', Floor)) then
    RaiseException('Unreadable PawnIO versions in the installer.');
  if ComparePackedVersion(Have, Bundled) >= 0 then
    Log('PawnIO ' + Installed + ' is installed; the bundled {#PawnIoVersion} is not newer.')
  else if ComparePackedVersion(Have, Floor) < 0 then
    Log('PawnIO ' + Installed + ' is older than {#PawnIoUpgradesFrom}, which the bundled PawnIO '
      + 'installer cannot upgrade in place. Leaving it as it is.')
  else begin
    Log('PawnIO ' + Installed + ' is older than the bundled {#PawnIoVersion}.');
    Result := 'upgrade';
  end;
end;

// The one line the Ready page shows about PawnIO, or '' when Setup leaves PawnIO alone.
function PawnIoNote(): String;
var
  Action: String;
begin
  Action := PawnIoAction();
  if Action = 'install' then
    Result := 'Setup will install the free PawnIO driver (by namazso), which mdfan needs to reach the fans.'
  else if Action = 'upgrade' then
    Result := 'Setup will update the PawnIO driver (by namazso) to version {#PawnIoVersion}.'
  else
    Result := '';
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
var
  Note: String;
begin
  Result := '';
  if MemoDirInfo <> '' then Result := Result + MemoDirInfo + NewLine + NewLine;
  if MemoTasksInfo <> '' then Result := Result + MemoTasksInfo + NewLine + NewLine;
  Note := PawnIoNote();
  if Note <> '' then Result := Result + 'PawnIO driver:' + NewLine + Space + Note;
end;

function NeedRestart(): Boolean;
begin
  Result := PawnIoRestart;
end;

// Installs or upgrades PawnIO with the bundled installer and waits for it. Returns '' when PawnIO
// is now installed and current, otherwise why not. Runs only from PrepareToInstall, after an old
// engine has stopped, so no mdfan process holds the driver.
function SetUpPawnIo(Action: String): String;
var
  Staged, Params: String;
  ResultCode, Show: Integer;
  CreatedApp: Boolean;
begin
  Result := '';
  Log('PawnIO: ' + Action + ' version {#PawnIoVersion} with the bundled installer.');
  // {tmp} is writable by the user's unelevated programs. Run a copy from the installation
  // folder instead, after the install-tree check and the hash check on that copy.
  Staged := ExpandConstant('{app}\PawnIO_setup.exe');
  CreatedApp := not DirExists(ExpandConstant('{app}'));
  try
    try
      ExtractTemporaryFile('PawnIO_setup.exe');
      if CreatedApp and not CreateDir(ExpandConstant('{app}')) then
        Result := 'Setup could not create the installation folder for the PawnIO installer.'
      else if not CopyFile(ExpandConstant('{tmp}\PawnIO_setup.exe'), Staged, False) then
        Result := 'Setup could not prepare the bundled PawnIO installer.'
      else if not TrustedInstallTree() then
        Result := 'Setup could not verify that only administrators can change the PawnIO installer it prepared.'
      else if CompareText(GetSHA256OfFile(Staged), '{#PawnIoSha256}') <> 0 then
        Result := 'The bundled PawnIO installer is damaged (its SHA-256 does not match).'
      else begin
        Params := '-install';
        Show := SW_SHOWNORMAL;
        if WizardSilent then begin
          Params := Params + ' -silent';
          Show := SW_HIDE;
        end;
        if not Exec(Staged, Params, ExpandConstant('{app}'), Show, ewWaitUntilTerminated, ResultCode) then
          Result := 'Setup could not start the PawnIO installer: ' + SysErrorMessage(ResultCode)
        else begin
          // PawnIO's installer returns Windows error codes; 3010 is success with a restart needed.
          Log('PawnIO installer exit code: ' + IntToStr(ResultCode));
          if ResultCode = 3010 then
            PawnIoRestart := True
          else if ResultCode <> 0 then
            Result := 'The PawnIO installer failed with code ' + IntToStr(ResultCode) + ': '
              + SysErrorMessage(ResultCode);
        end;
      end;
    except
      Result := 'Setup could not run the bundled PawnIO installer: ' + GetExceptionMessage;
    end;
  finally
    if FileExists(Staged) and not DeleteFile(Staged) then
      Log('Could not delete ' + Staged);
    // Setup creates the folder again when it copies mdfan's files.
    if CreatedApp then RemoveDir(ExpandConstant('{app}'));
  end;
  if Result = '' then begin
    if not RegKeyExists(HKLM64, '{#PawnIoKey}') then
      Result := 'The PawnIO installer finished, but PawnIO is still not installed.'
    else if PawnIoAction() <> '' then
      Result := 'The PawnIO installer finished, but PawnIO is still older than {#PawnIoVersion}.';
  end;
  if Result <> '' then begin
    Log(Result);
    Result := Result + ' mdfan needs the PawnIO driver, so nothing was installed. Install PawnIO from '
      + 'https://pawnio.eu, then run this setup again.';
  end;
end;

// Runs `release all` with a recovery tool and waits for it. True only for exit code 0, which
// fanctl-poc returns once every board header's release transaction completed and a later read
// showed automatic mode; that read is what clears the header's PendingHeaders bit. Any failure
// (Fan Control running, PawnIO unusable, another writer active, a header not confirmed) is 1 and
// keeps the records. The tool's output goes to the Setup log and to RecoveryLog.
function ReleaseAll(Tool: String): Boolean;
var
  ResultCode, I, N: Integer;
  Output: TExecOutput;
  Lines: TArrayOfString;
  Status: String;
begin
  Result := False;
  try
    if not ExecAndCaptureOutput(Tool, 'release all', ExpandConstant('{app}'), SW_HIDE,
                                ewWaitUntilTerminated, ResultCode, Output) then
      Status := 'could not start: ' + SysErrorMessage(ResultCode)
    else begin
      Status := 'exit code ' + IntToStr(ResultCode);
      Result := ResultCode = 0;
    end;
  except
    Status := 'could not run: ' + GetExceptionMessage;
  end;
  SetArrayLength(Lines, 1 + GetArrayLength(Output.StdOut) + GetArrayLength(Output.StdErr));
  Lines[0] := 'mdfan Setup ran "' + Tool + '" release all: ' + Status;
  N := 1;
  for I := 0 to GetArrayLength(Output.StdOut) - 1 do begin
    Lines[N] := Output.StdOut[I];
    N := N + 1;
  end;
  for I := 0 to GetArrayLength(Output.StdErr) - 1 do begin
    Lines[N] := Output.StdErr[I];
    N := N + 1;
  end;
  for I := 0 to N - 1 do
    Log('Recovery: ' + Lines[I]);
  if not (ForceDirectories(ExtractFileDir(RecoveryLog)) and SaveStringsToUTF8File(RecoveryLog, Lines, False)) then
    Log('Could not write ' + RecoveryLog);
end;

// A hand-back record is outstanding (PendingHeaders is not zero) and no hardware writer is
// active: make PawnIO available, then hand the recorded headers back with the recovery tool.
// Returns '' when the tool confirmed every header and the record reads clear again, otherwise
// why not. Setup never clears the record itself. Runs only from PrepareToInstall, with the
// maintenance lock held on entry and on return.
function RepairHandBack(): String;
var
  Action, Tool, ToolName, Staged: String;
  CreatedApp, Released: Boolean;
begin
  Result := '';
  Log('Header hand-back is unconfirmed (PendingHeaders is not zero); Setup runs the recovery tool.');
  // 1. The tool reaches the fans through PawnIO, which may have been removed or be old. Same
  //    step and checks as a normal install; no hardware writer is active (checked by the caller).
  Action := PawnIoAction();
  if Action <> '' then begin
    Result := SetUpPawnIo(Action);
    if Result <> '' then begin
      Result := 'Header hand-back is unconfirmed, and the recovery tool that hands the fans back '
        + 'to the BIOS needs the PawnIO driver. ' + Result;
      Exit;
    end;
  end;

  // 2. The installed tool, from the protected installation tree. Only if it is missing, the
  //    tool from this setup, staged the way SetUpPawnIo stages the PawnIO installer: copied
  //    from {tmp} (writable by the user's programs) into the installation folder, then the
  //    install-tree check and the hash check on that copy.
  Tool := ExpandConstant('{app}\fanctl-poc.exe');
  ToolName := '"' + Tool + '" release all';
  Staged := ExpandConstant('{app}\fanctl-poc-recovery.exe');
  CreatedApp := False;
  Released := False;
  try
    try
      if FileExists(Tool) then begin
        if not TrustedInstallTree() then
          Result := 'Setup could not verify that only administrators can change the installed recovery tool.';
      end else begin
        Log('The installed recovery tool is missing; using the one in this setup.');
        Tool := Staged;
        ToolName := 'fanctl-poc release all (from this setup; the installed copy is missing)';
        CreatedApp := not DirExists(ExpandConstant('{app}'));
        ExtractTemporaryFile('fanctl-poc-recovery.exe');
        if CreatedApp and not CreateDir(ExpandConstant('{app}')) then
          Result := 'Setup could not create the installation folder for the recovery tool.'
        else if not CopyFile(ExpandConstant('{tmp}\fanctl-poc-recovery.exe'), Staged, False) then
          Result := 'Setup could not prepare the recovery tool.'
        else if not TrustedInstallTree() then
          Result := 'Setup could not verify that only administrators can change the recovery tool it prepared.'
        else if CompareText(GetSHA256OfFile(Staged), '{#RecoverySha256}') <> 0 then
          Result := 'The recovery tool in this setup is damaged (its SHA-256 does not match).';
      end;
      if Result = '' then begin
        // 3. The tool takes the machine-wide writer lease, and every writer refuses while the
        //    maintenance lock exists, so release it only for this one run. PawnIO is already in
        //    place; the lock is taken again before anything else changes.
        EndMaintenance();
        Released := ReleaseAll(Tool);
        if not BeginMaintenance() then
          Result := 'Another maintenance operation started while Setup was running the recovery tool.';
      end;
    except
      Result := 'Setup could not run the recovery tool: ' + GetExceptionMessage;
    end;
  finally
    if FileExists(Staged) and not DeleteFile(Staged) then
      Log('Could not delete ' + Staged);
    // Setup creates the folder again when it copies mdfan's files.
    if CreatedApp then RemoveDir(ExpandConstant('{app}'));
  end;

  // 4. Check again under the lock. An engine that started while the lock was released is asked
  //    to stop (it hands the fans back); stop --quiet also requires the record to be clear.
  if Result = '' then begin
    if not Released then begin
      Result := 'Header hand-back is unconfirmed: the recovery tool (' + ToolName + ') could not '
        + 'confirm that every fan header is back on BIOS control. Its output is in ' + RecoveryLog
        + '. Close Fan Control if it is running, then run this setup again.';
      if PawnIoRestart then
        Result := Result + ' The PawnIO installer asked for a restart: restart the computer first.'
      else
        Result := Result + ' If it fails again, restart the computer and run this setup again.';
    end else if not StopEngine() and not PendingHandBack() then begin
      if PendingGpu() and WriterIdle() then Result := GpuRecoveryMessage()
      else Result := StopFailedMessage;
    end else if PendingGpu() then
      Result := GpuRecoveryMessage()
    else if not WriterIdle() or PendingHandBack() then
      Result := 'Header hand-back is still unconfirmed after the recovery tool (' + ToolName
        + ') ran: PendingHeaders is not clear. Its output is in ' + RecoveryLog
        + '. Restart the computer, then run this setup again.';
  end;
  if Result <> '' then
    Log(Result)
  else
    Log('The recovery tool confirmed every header; PendingHeaders is clear.');
end;

// Whether the window was reopened after an update, as the next window start reads it
// (crates/fanctl/src/update.rs, RELAUNCH_FILE).
function RelaunchRecord: String;
begin
  Result := ExpandConstant('{app}\update-relaunch.txt');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Action: String;
  Stopped: Boolean;
begin
  Result := '';
  // Setup can call this again after a refusal (interactive mode): verify the tree again.
  TreeTrusted := False;
  if not InstallDirMatches() then begin
    Result := 'mdfan requires the Program Files\mdfan installation folder.';
    Exit;
  end;
  if not TrustedInstallTree() then begin
    Result := 'Setup could not verify that only administrators can change the installation files.';
    Exit;
  end;
  TreeTrusted := True;
  // A reopen record from an earlier update must not speak for this attempt, which may still
  // fail before the programs are replaced (it then leaves none; the waiter records the failure).
  if FileExists(RelaunchRecord) and not DeleteFile(RelaunchRecord) then
    Log('Could not delete ' + RelaunchRecord);
  if not BeginMaintenance() then begin
    Result := 'Another maintenance operation is already active. If no other mdfan setup or update '
      + 'is running, a program that is not running as an administrator holds the lock '
      + '(Global\mdfan-file-maintenance): end it or restart the computer, then run this setup again.';
    Exit;
  end;
  // An upgrade: stop the old engine (it hands the fans back to the BIOS and exits) before its
  // files are overwritten. mdfan.exe windows are closed by Restart Manager, after this step.
  // The stop also fails while a hand-back record is outstanding, so tell the two apart.
  Stopped := StopEngine();
  if PendingGpu() then begin
    if WriterIdle() then Result := GpuRecoveryMessage()
    else Result := StopFailedMessage;
  end else if PendingHandBack() then begin
    // Repair only with no writer left: PawnIO may be replaced next, and nothing may hold it.
    if not WriterIdle() then
      Result := StopFailedMessage
    else
      Result := RepairHandBack();
  end else if not Stopped then
    Result := StopFailedMessage;
  // Install or upgrade PawnIO only now: an old engine has stopped and handed the fans back, and
  // the new one starts after the files are copied (ssPostInstall). After a repair this finds
  // PawnIO current already.
  if Result = '' then begin
    Action := PawnIoAction();
    if Action <> '' then Result := SetUpPawnIo(Action);
  end;
  if Result <> '' then EndMaintenance();
end;

// Runs before Uninstall asks for confirmation, so it only reads: nothing is stopped or removed
// here, and cancelling the confirmation leaves the engine and its logon task in place.
function InitializeUninstall(): Boolean;
begin
  Result := TrustedInstallTree();
  if not Result then
    SuppressibleMsgBox('Uninstall stopped before changing anything: Setup could not verify that '
      + 'only administrators can change the installation files.', mbError, MB_OK, IDOK);
end;

// After confirmation and before any file is deleted: stop the engine (it hands the fans back),
// verify the durable hand-back record and remove the logon task. Abort here ends Uninstall
// with every file, including the recovery tool, still in place.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep <> usUninstall then Exit;
  if not (BeginMaintenance() and Exec(EngineExe, 'uninstall --quiet', ExpandConstant('{app}'), SW_HIDE,
                 ewWaitUntilTerminated, ResultCode) and (ResultCode = 0)) then begin
    EndMaintenance();
    // The uninstaller does not carry PawnIO, which the recovery tool needs; Setup does.
    if PendingGpu() and WriterIdle() then
      SuppressibleMsgBox(GpuRecoveryMessage(), mbError, MB_OK, IDOK)
    else if PendingHandBack() then
      SuppressibleMsgBox('Uninstall stopped before removing anything: a fan header''s hand-back to '
        + 'the BIOS is unconfirmed. Run the mdfan setup once (it installs the PawnIO driver if '
        + 'needed and hands the fans back to the BIOS), then uninstall again. Details are in the '
        + 'engine log: ' + EngineLog, mbError, MB_OK, IDOK)
    else
      SuppressibleMsgBox('Uninstall stopped. The engine could not confirm hand-back and task removal. '
        + 'The recovery tools remain installed. See the engine log.', mbError, MB_OK, IDOK);
    Abort;
  end;
end;

// What Setup records when mdfan.exe --relaunch-unelevated could not record it itself. UTF-8, as
// the window reads it: the reason can hold Windows' localized error text. The at= line makes each
// attempt's record differ, so the window shows a repeated failure again. Written to a temporary
// file and renamed, so the window never reads half a record.
procedure RecordRelaunchFailure(Why: String);
var
  Line, Temp: String;
begin
  Log('The window was not reopened: ' + Why);
  if FileExists(RelaunchRecord) then Exit; // The helper recorded it.
  Line := Why;
  StringChangeEx(Line, #13, ' ', True);
  StringChangeEx(Line, #10, ' ', True);
  Temp := RelaunchRecord + '.tmp';
  if not (SaveStringToFile(Temp, Utf8Encode('version={#AppVersion}' + #13#10 + 'relaunch=failed' + #13#10
            + 'error=' + Line + #13#10 + 'at=' + GetDateTimeString('yyyymmddhhnnsszzz', '-', ':') + #13#10), False)
          and RenameFile(Temp, RelaunchRecord)) then begin
    Log('Could not write ' + RelaunchRecord);
    DeleteFile(Temp);
  end;
end;

// Keeps Setup's log of an update beside the programs as update-setup.log. Setup logs into the
// update's staging folder, which the waiter removes after Setup exits: the updater passes
// /LOG="<staging>\setup.log", and an older updater passed no /LOG, so Setup logged to its TEMP,
// the same folder. This runs before Setup exits, so the log is still there. Written only into
// the folder PrepareToInstall verified as admin-only; a failure to copy changes nothing else.
procedure DeinitializeSetup();
var
  Source, Dest: String;
  Text: AnsiString;
begin
  if not (IsUpdate and TreeTrusted) then Exit;
  Source := ExpandConstant('{log}');
  Dest := ExpandConstant('{app}\update-setup.log');
  if (Source = '') or (CompareText(Source, Dest) = 0) then Exit;
  // These lines reach only the staged log, which the waiter removes after Setup exits: they can
  // be read only while the update is still running.
  if not LoadStringFromLockedFile(Source, Text) then
    Log('Could not read this log to copy it to ' + Dest)
  else if not SaveStringToFile(Dest, Text, False) then
    Log('Could not copy this log to ' + Dest);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssPostInstall then begin
    EndMaintenance(); // All program files are now in place.
    // Register the "mdfan engine" logon task and start the engine: hidden and waited, no
    // prompts (Setup is elevated already). --quiet reports through the exit code.
    if (not Exec(EngineExe, 'install --quiet', ExpandConstant('{app}'), SW_HIDE,
                ewWaitUntilTerminated, ResultCode)) or (ResultCode <> 0) then begin
      StartupFailed := True;
      Log('Failed to start the updated engine. See ' + EngineLog);
      if PawnIoRestart then
        Log('The PawnIO installer asked for a restart, which the engine may need first.');
      if not WizardSilent and not IsUpdate and PawnIoRestart then
        MsgBox('mdfan was installed, but the engine could not start yet: the PawnIO driver needs a '
             + 'restart of the computer first. After restarting, run "' + EngineExe + ' install" in '
             + 'an administrator command prompt if mdfan still shows no engine. Details are in the '
             + 'engine log: ' + EngineLog,
             mbError, MB_OK)
      else if not WizardSilent and not IsUpdate then
        MsgBox('mdfan was installed, but the engine could not be set up to start at logon, so the '
             + 'fans are not under mdfan''s control yet. Run "' + EngineExe + ' install" in an '
             + 'administrator command prompt to try again. What went wrong is in the engine log: '
             + EngineLog,
             mbError, MB_OK);
    end;
  end;
  if (CurStep = ssDone) and IsUpdate then begin
    if StartupFailed then
      RecordRelaunchFailure('the engine could not be started, so Setup did not reopen the window; see the engine log')
    // ShellExecuteEx("runas") starts Setup elevated, so runasoriginaluser cannot recover
    // the original token. The helper asks the interactive Explorer desktop to open mdfan, waits
    // up to 10 seconds for the window to appear, records the outcome in update-relaunch.txt, and
    // prints any error into this log.
    else if not ExecAndLogOutput(ExpandConstant('{app}\mdfan.exe'), '--relaunch-unelevated',
                ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode, nil) then
      RecordRelaunchFailure('Setup could not run mdfan.exe --relaunch-unelevated: ' + SysErrorMessage(ResultCode))
    else if ResultCode <> 0 then
      RecordRelaunchFailure('mdfan.exe --relaunch-unelevated exited with code ' + IntToStr(ResultCode))
    else
      Log('The mdfan window reopened.');
  end;
end;
