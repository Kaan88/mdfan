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
  #define AppVersion "0.1.0"
#endif

; Where the built window exe comes from. /DMdfanExe=<path> swaps in a stand-in, so the script
; can be compile-checked while the window itself is not building.
#ifndef MdfanExe
  #error Missing Cargo executable paths. Use tools/build-installer.ps1.
#endif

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

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Extracted on demand by PrepareToInstall, never installed or uninstalled with mdfan (other
; programs use PawnIO too). First in the list so extracting it decompresses nothing else.
Source: "{#PawnIoSetup}"; DestName: "PawnIO_setup.exe"; Flags: dontcopy noencryption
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
; Written by the window's PawnIO install helper (mdfan.exe --install-pawnio).
Type: files; Name: "{app}\pawnio-result.txt"
; Staged by PrepareToInstall and deleted after it ran; listed in case Setup was interrupted.
Type: files; Name: "{app}\PawnIO_setup.exe"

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
  Maintenance: THandle;
  // The PawnIO installer exited with ERROR_SUCCESS_REBOOT_REQUIRED.
  PawnIoRestart: Boolean;

function CreateMaintenanceMutex(Attributes: THandle; InitialOwner: Integer; Name: String): THandle;
  external 'CreateMutexW@kernel32.dll stdcall';
function CloseMaintenanceMutex(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function BeginMaintenance(): Boolean;
begin
  Maintenance := CreateMaintenanceMutex(0, 0, 'Global\mdfan-file-maintenance');
  Result := Maintenance <> 0;
  if Result and (DLLGetLastError = 183) then begin
    CloseMaintenanceMutex(Maintenance);
    Maintenance := 0;
    Result := False;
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

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  Action: String;
begin
  Result := '';
  if not InstallDirMatches() then begin
    Result := 'mdfan requires the Program Files\mdfan installation folder.';
    Exit;
  end;
  if not TrustedInstallTree() then begin
    Result := 'Setup could not verify that only administrators can change the installation files.';
    Exit;
  end;
  if not BeginMaintenance() then begin
    Result := 'Another maintenance operation is already active.';
    Exit;
  end;
  // An upgrade: stop the old engine (it hands the fans back to the BIOS and exits) before its
  // files are overwritten. mdfan.exe windows are closed by Restart Manager, after this step.
  // --quiet: exit code 0 when no engine runs afterwards, 1 when it would not stop.
  if FileExists(EngineExe) and
     ((not Exec(EngineExe, 'stop --quiet', ExpandConstant('{app}'), SW_HIDE,
               ewWaitUntilTerminated, ResultCode)) or (ResultCode <> 0)) then
    Result := 'Setup could not stop the running mdfan engine, so it cannot replace the engine''s '
              + 'files. Exit mdfan-engine from its tray icon (or restart the computer), then run '
              + 'this setup again.';
  if PendingHandBack() then
    Result := 'Header hand-back is unconfirmed. Run the installed recovery tool before upgrading.';
  // Install or upgrade PawnIO only now: an old engine has stopped and handed the fans back, and
  // the new one starts after the files are copied (ssPostInstall).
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
    SuppressibleMsgBox('Uninstall stopped. The engine could not confirm hand-back and task removal. '
      + 'The recovery tools remain installed. See the engine log.', mbError, MB_OK, IDOK);
    Abort;
  end;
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
  if (CurStep = ssDone) and IsUpdate and not StartupFailed then begin
    // ShellExecuteEx("runas") starts Setup elevated, so runasoriginaluser cannot recover
    // the original token. The helper asks the interactive Explorer desktop to open mdfan.
    if (not Exec(ExpandConstant('{app}\mdfan.exe'), '--relaunch-unelevated',
                ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode)) or
       (ResultCode <> 0) then
      Log('Could not reopen mdfan through Explorer.');
  end;
end;
