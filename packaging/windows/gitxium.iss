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

[Code]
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
