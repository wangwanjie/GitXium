; Inno Setup script for the Windows installer. scripts/package_windows.sh passes the defines.
; Installs per user by default, so no administrator rights are needed.

[Setup]
; Never change the AppId: it is how upgrades find the existing installation
AppId={{8F4C2B7E-3A51-4D0E-9C1A-6B2E5D9F7A34}
AppName=GitXium
AppVersion={#AppVersion}
AppPublisher=GitXium contributors
AppPublisherURL=https://github.com/wangwanjie/GitXium
DefaultDirName={autopf}\GitXium
DefaultGroupName=GitXium
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
ChangesEnvironment=yes
LicenseFile={#StageDir}\LICENSE.txt
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\GitXium.exe
OutputDir={#OutputDir}
OutputBaseFilename=GitXium_{#AppVersion}_windows_x64_setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked
Name: "addtopath"; Description: "Add the gitxium command to PATH"

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{group}\GitXium"; Filename: "{app}\GitXium.exe"
Name: "{autodesktop}\GitXium"; Filename: "{app}\GitXium.exe"; Tasks: desktopicon

[Registry]
; HKA is the user's own part of the registry unless installed for everybody
Root: HKA; Subkey: "Software\Classes\gitxium"; ValueType: string; ValueData: "URL:GitXium"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\gitxium"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\gitxium\DefaultIcon"; ValueType: string; ValueData: "{app}\GitXium.exe,0"
; A web page chooses what replaces %1 and can end the quotes; after --link everything but one link is ignored
Root: HKA; Subkey: "Software\Classes\gitxium\shell\open\command"; ValueType: string; ValueData: """{app}\GitXium.exe"" --link ""%1"""

[Run]
Filename: "{app}\GitXium.exe"; Description: "{cm:LaunchProgram,GitXium}"; Flags: nowait postinstall skipifsilent
; An update that GitXium started itself. It may run as administrator, the application must not
Filename: "{app}\GitXium.exe"; Flags: nowait runasoriginaluser; Check: IsUpdate

[UninstallDelete]
Type: files; Name: "{app}\cli\gitxium.exe.old"

[Code]
const
  ProcessSynchronize = $100000;
  WaitObject0 = 0;
  // Long enough for a question about work that is not saved
  WaitForExit = 600000;

function OpenProcess(Access: DWORD; Inherit: BOOL; Process: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Milliseconds: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

var
  Installed: Boolean;

// GitXium passes its process number (crates/gitxium-core/src/update/install.rs)
function UpdatedProcess: DWORD;
begin
  Result := StrToIntDef(ExpandConstant('{param:UPDATEPID|0}'), 0);
end;

function IsUpdate: Boolean;
begin
  Result := UpdatedProcess <> 0;
end;

function RunningCli: String;
begin
  Result := ExpandConstant('{app}\cli\gitxium.exe');
end;

// Runs after any question for permission, so from here on GitXium may end
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Process: THandle;
  Ready: String;
begin
  Result := '';
  if IsUpdate then
  begin
    Process := OpenProcess(ProcessSynchronize, False, UpdatedProcess);
    Ready := ExpandConstant('{param:UPDATEREADY|}');
    if Ready <> '' then
    begin
      SaveStringToFile(Ready, 'ready', False);
    end;
    if Process <> 0 then
    begin
      if WaitForSingleObject(Process, WaitForExit) <> WaitObject0 then
      begin
        Result := 'GitXium is still running.';
      end;
      CloseHandle(Process);
    end;
  end;
  // An agent may keep the command line tool running as its MCP server. A running program can be
  // renamed but not overwritten
  if Result = '' then
  begin
    DeleteFile(RunningCli + '.old');
    RenameFile(RunningCli, RunningCli + '.old');
  end;
end;

procedure DeinitializeSetup;
var
  Code: Integer;
begin
  if Installed then
  begin
    exit;
  end;
  // Not set when Setup ends before a folder is known
  try
    if (not FileExists(RunningCli)) and FileExists(RunningCli + '.old') then
    begin
      RenameFile(RunningCli + '.old', RunningCli);
    end;
    // The update failed after GitXium had ended for it: bring back the version that is there. If it
    // still runs, it only comes to the front
    if IsUpdate and FileExists(ExpandConstant('{app}\GitXium.exe')) then
    begin
      ExecAsOriginalUser(ExpandConstant('{app}\GitXium.exe'), '', '', SW_SHOWNORMAL, ewNoWait, Code);
    end;
  except
    Log(GetExceptionMessage);
  end;
end;

// PATH is edited in code because [Registry] can only replace the whole value and could not
// remove our entry again on uninstall.

function EnvironmentRoot: Integer;
begin
  if IsAdminInstallMode then
  begin
    Result := HKEY_LOCAL_MACHINE;
  end
  else
  begin
    Result := HKEY_CURRENT_USER;
  end;
end;

function EnvironmentKey: String;
begin
  if IsAdminInstallMode then
  begin
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end
  else
  begin
    Result := 'Environment';
  end;
end;

procedure UpdatePath(Add: Boolean);
var
  Paths, Entry: String;
  Position: Integer;
begin
  Entry := ExpandConstant('{app}\cli');
  if not RegQueryStringValue(EnvironmentRoot, EnvironmentKey, 'Path', Paths) then
  begin
    Paths := '';
  end;
  Position := Pos(';' + Uppercase(Entry) + ';', ';' + Uppercase(Paths) + ';');
  if Add and (Position = 0) then
  begin
    if (Paths <> '') and (Paths[Length(Paths)] <> ';') then
    begin
      Paths := Paths + ';';
    end;
    Paths := Paths + Entry;
  end
  else if (not Add) and (Position > 0) then
  begin
    Delete(Paths, Position, Length(Entry) + 1);
  end
  else
  begin
    exit;
  end;
  RegWriteExpandStringValue(EnvironmentRoot, EnvironmentKey, 'Path', Paths);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    Installed := True;
    // Fails while it is still running; the next update or the uninstaller removes it then
    DeleteFile(RunningCli + '.old');
  end;
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
  begin
    UpdatePath(True);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    UpdatePath(False);
  end;
end;
