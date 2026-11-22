#ifndef MyAppVersion
#define MyAppVersion "1.0.1"
#endif

[Setup]
AppId={{8B6A9F3E-4D1C-4A7B-9C2E-5F1A2D3B4C5E}
AppName=Tachyon
AppVersion={#MyAppVersion}
AppPublisher=mariyaholic
AppPublisherURL=https://github.com/mariyaholic/tachyon
AppSupportURL=https://github.com/mariyaholic/tachyon
DefaultDirName={autopf}\Tachyon
DefaultGroupName=Tachyon
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
LicenseFile=..\LICENSE
SetupIconFile=..\crates\app\assets\icons\tachyon.ico
UninstallDisplayIcon={app}\tachyon.exe
OutputDir=..\target\installer
OutputBaseFilename=tachyon-{#MyAppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "..\target\release\tachyon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\tachyon-idx.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\app\assets\fonts\OFL.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Tachyon"; Filename: "{app}\tachyon.exe"
Name: "{group}\Uninstall Tachyon"; Filename: "{uninstallexe}"

[Tasks]
Name: "autostart"; Description: "Start Tachyon hidden at sign-in"; Flags: checkedonce
Name: "service"; Description: "Install NTFS change-journal service (fast indexing, requires admin)"; Check: IsAdminInstallMode; Flags: checkedonce
Name: "contextmenu"; Description: "Add 'Search with Tachyon' to folder right-click menu"; Flags: unchecked
Name: "defaultapp"; Description: "Register Tachyon in Windows Default Apps (search-ms:)"; Flags: unchecked
Name: "dailyupdate"; Description: "Check for updates daily (single HEAD request, zero background polling)"; Flags: checkedonce

[Run]
Filename: "{app}\tachyon.exe"; Parameters: "autostart enable"; Tasks: autostart; Check: not WizardSilent; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\tachyon.exe"; Parameters: "integration context-menu enable"; Tasks: contextmenu; Check: not WizardSilent; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\tachyon.exe"; Parameters: "integration default-app enable"; Tasks: defaultapp; Check: not WizardSilent; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\tachyon.exe"; Parameters: "service remove"; Tasks: service; Check: IsAdminInstallMode; Flags: runhidden waituntilterminated
Filename: "{app}\tachyon.exe"; Parameters: "service install"; Tasks: service; Check: IsAdminInstallMode; Flags: runhidden waituntilterminated
Filename: "{app}\tachyon.exe"; Parameters: "service start"; Tasks: service; Check: IsAdminInstallMode; Flags: runhidden waituntilterminated
Filename: "{app}\tachyon.exe"; Parameters: "update --set-policy daily"; Tasks: dailyupdate; Check: not WizardSilent; Flags: runhidden waituntilterminated runasoriginaluser
Filename: "{app}\tachyon.exe"; Description: "Launch Tachyon"; Flags: nowait postinstall skipifsilent runasoriginaluser
Filename: "{app}\tachyon.exe"; Flags: nowait skipifnotsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\tachyon.exe"; Parameters: "autostart disable"; Flags: runhidden waituntilterminated; RunOnceId: "DisableAutostart"
Filename: "{app}\tachyon.exe"; Parameters: "integration context-menu disable"; Flags: runhidden waituntilterminated; RunOnceId: "DisableContextMenu"
Filename: "{app}\tachyon.exe"; Parameters: "integration default-app disable"; Flags: runhidden waituntilterminated; RunOnceId: "DisableDefaultApp"
Filename: "{app}\tachyon.exe"; Parameters: "service stop"; Check: IsAdminInstallMode; Flags: runhidden waituntilterminated; RunOnceId: "StopService"
Filename: "{app}\tachyon.exe"; Parameters: "service remove"; Check: IsAdminInstallMode; Flags: runhidden waituntilterminated; RunOnceId: "RemoveService"

[Code]
procedure StopRunningTachyon();
var
  ResultCode: Integer;
begin
  if IsAdminInstallMode then
  begin
    Exec(ExpandConstant('{sys}\sc.exe'), 'stop TachyonIdx', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(500);
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM tachyon-idx.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM tachyon.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningTachyon();
  Sleep(300);
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
  begin
    StopRunningTachyon();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopRunningTachyon();
  end;
end;
