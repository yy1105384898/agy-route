; agy-route Windows x64 User-Level Installer (Inno Setup 6)
; Zero-UAC install to %LOCALAPPDATA%\Programs\agy-route with LZMA2 compression.
; Build locally or in GitHub Actions:
;   ISCC.exe /DMyAppVersion=1.0.0 /DMyOutputBase=agy-route-v1.0.0-windows-x86_64-setup installer\agy-route.iss

#ifndef MyAppVersion
  #define MyAppVersion "1.0.0"
#endif

#ifndef MyOutputBase
  #define MyOutputBase "agy-route-v" + MyAppVersion + "-windows-x86_64-setup"
#endif

#define MyAppName "agy-route"
#define MyAppPublisher "weidu12123"
#define MyAppURL "https://github.com/weidu12123/agy-route"
#define MyAppExeName "agy-route.exe"

[Setup]
AppId={{8E9D4F2A-6C31-4B7A-9F5E-1A2B3C4D5E6F}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} v{#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename={#MyOutputBase}
SetupIconFile=..\assets\icons\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=agy-route.exe,agy-route-cli.exe
RestartApplications=no
LicenseFile=..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut for agy-route"; GroupDescription: "Additional icons:"

[Files]
Source: "..\target\release\agy-route.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\agy-route-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\mihomo.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\target\release\sing-box.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README_EN.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\native_ui\LICENSE"; DestDir: "{app}"; DestName: "LICENSE-agy-powertools.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch {#MyAppName} (opens first-run setup wizard)"; Flags: nowait postinstall skipifsilent
Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"; Flags: nowait skipifnotsilent; Check: ShouldAutoLaunchSilent

[Code]
function ShouldAutoLaunchSilent(): Boolean;
var
  I: Integer;
begin
  Result := True;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), '/NOLAUNCH') = 0 then
    begin
      Result := False;
      Exit;
    end;
  end;
end;

procedure StopRunningAgyRoute();
var
  ResultCode: Integer;
begin
  // agy-route hides to system tray on WM_CLOSE, so explicitly stop any running tray instance
  // before overwriting files or uninstalling to prevent stale single-instance windows from staying alive.
  // Managed mihomo.exe is bound to a Windows KILL_ON_JOB_CLOSE Job Object and exits automatically
  // when agy-route.exe terminates (never taskkill mihomo.exe globally to avoid touching external proxy apps).
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM agy-route.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM agy-route-cli.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningAgyRoute();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningAgyRoute();
  Result := True;
end;
