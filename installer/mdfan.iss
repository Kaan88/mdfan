; Inno Setup 6 script for mdfan, compiled by tools\build-installer.ps1:
;
;   ISCC installer\mdfan.iss /DAppVersion=<version>
;
; Paths are relative to this file's folder. Compiling runs none of the programs: the engine's
; install / stop / uninstall commands below are executed by Setup and Uninstall only.

#define AppName "mdfan"
#define AppPublisher "Kaan88"
#define AppUrl "https://github.com/Kaan88/mdfan"
; The only accepted destination, used by DefaultDirName and by every Setup and Uninstall check.
; Pascal strings in [Code] are literal: one backslash is one path separator.
#define InstallDir "{autopf}\mdfan"
; Where the PawnIO installer records itself (64-bit registry view); the engine reads the same
; key (crates/fanctl-hw/src/pawnio.rs).
#define PawnIoKey "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO"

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

function InitializeSetup(): Boolean;
var
  ResultCode: Integer;
begin
  Result := True;
  // mdfan cannot reach the hardware without the PawnIO driver. HKLM64: the PawnIO installer is
  // 64-bit, so its uninstall entry lives in the 64-bit registry view.
  if not RegKeyExists(HKLM64, '{#PawnIoKey}') then begin
    if not WizardSilent and not IsUpdate and (MsgBox('mdfan needs the free PawnIO driver, and it is not installed on this computer. '
              + 'Install PawnIO first, then run this setup again.' + #13#10 + #13#10
              + 'Open the PawnIO website (https://pawnio.eu) now?',
              mbError, MB_YESNO) = IDYES) then
      ShellExec('open', 'https://pawnio.eu', '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);
    Result := False;
  end;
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

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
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
      if not WizardSilent and not IsUpdate then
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
