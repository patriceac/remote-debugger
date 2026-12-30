#ifndef AppVersion
  #error AppVersion must be supplied by scripts\Build-Installer.ps1
#endif
#ifdef NativeStandby
  #ifndef ReleaseDir
    #error The local trial requires its own ReleaseDir
  #endif
  #ifdef RelayProfilePath
    #error The local trial must retain the existing network profile
  #endif
#endif

#ifdef NativeDesktopDir
  #ifndef NativeStandby
    #error The native desktop requires the signed machine-local Windows trial
  #endif
  #ifdef TrialBootstrap
    #error The desktop dogfood build must not be used by the remote setup
  #endif
#endif

#define AppName "Remote Debugger"
#define AppPublisher "Remote Debugger"
#define AppExeName "RemoteDebugger.exe"
#ifdef NativeDesktopDir
  #define LaunchExeName "RemoteDebugger.Tray.exe"
#else
  #define LaunchExeName AppExeName
#endif

[Setup]
AppId={{B12489BE-DF12-4DD2-AFD4-FB82B032BE05}
AppName={#AppName}
SetupMutex=Global\RemoteDebugger.Setup.B12489BE-DF12-4DD2-AFD4-FB82B032BE05
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
DefaultGroupName=Remote Debugger
DisableProgramGroupPage=yes
DefaultDirName={autopf}\RemoteDebugger
DisableDirPage=yes
UsePreviousAppDir=no
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#ifdef NativeStandby
#ifdef NativeDesktopDir
OutputDir=..\artifacts\dogfood\0127\guarded\installer
#else
OutputDir=..\artifacts\dogfood\0127\installer
#endif
#ifdef TrialBootstrap
OutputBaseFilename=RemoteDebugger-{#AppVersion}-PC-YOLANDE2-Trial-Setup
#else
OutputBaseFilename=RemoteDebugger-{#AppVersion}-Local-Trial-Setup
#endif
#else
OutputDir=..\artifacts\installer
#ifdef RelayProfilePath
OutputBaseFilename=RemoteDebugger-{#AppVersion}-Private-Setup
#else
OutputBaseFilename=RemoteDebugger-{#AppVersion}-Setup
#endif
#endif
SetupIconFile=..\src\RemoteDebugger\Assets\RemoteDebugger.ico
UninstallDisplayIcon={app}\{#AppExeName}
#if defined(TrialBootstrap) || defined(NativeDesktopDir)
Compression=lzma2/fast
#else
Compression=lzma2/ultra64
#endif
SolidCompression=yes
WizardStyle=modern
; The rollback guard must be armed before the first process is stopped.
CloseApplications=no
RestartApplications=no
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} installer
VersionInfoCompany={#AppPublisher}
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no
UsePreviousLanguage=no
UsePreviousTasks=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

#ifdef AdminCredentialPath
  #ifndef RelayProfilePath
    #ifndef NativeStandby
      #error Controller credentials are restricted to private installers
    #endif
  #endif
  #include "ControllerMode.iss"
#endif

[Files]
#ifdef RelayProfilePath
; A signed relay address and public identifiers only. No enrollment credentials.
Source: "{#RelayProfilePath}"; DestDir: "{app}"; DestName: "RemoteDebugger-Internet.rdrelay"; Flags: ignoreversion deleteafterinstall
#endif
#ifdef NativeStandby
#ifndef FirewallRepair
  #error The Rust trial requires the signed LAN repair helper
#endif
Source: "{#FirewallRepair}"; DestName: "RemoteDebugger-LAN-Repair.exe"; Flags: dontcopy noencryption
#ifdef TrialBootstrap
Source: "{#TrialBootstrap}"; DestName: "RemoteDebugger-TrialBootstrap.exe"; Flags: dontcopy noencryption
Source: "{#TrialBootstrap}"; DestDir: "{app}"; DestName: "RemoteDebugger-TrialDesktopCheck.exe"; Flags: ignoreversion deleteafterinstall; Permissions: users-readexec
#endif
Source: "{#ReleaseDir}\RemoteDebugger.exe"; DestName: "RemoteDebugger-InstallerHelper.exe"; Flags: dontcopy noencryption
Source: "{#ReleaseDir}\RemoteDebugger.publisher.cer"; DestDir: "{app}"; Flags: ignoreversion
#ifdef NativeDesktopDir
Source: "{#ReleaseDir}\build-info.json"; DestName: "RemoteDebugger-InstallerBuild.json"; Flags: dontcopy noencryption
#else
Source: "{#ReleaseDir}\build-info.json"; DestDir: "{app}"; Flags: ignoreversion
#endif
#else
Source: "..\artifacts\release\RemoteDebugger.exe"; DestDir: "{app}"; Flags: ignoreversion; Check: FreshInstall
Source: "..\artifacts\release\RemoteDebugger.exe"; DestName: "RemoteDebugger-InstallerHelper.exe"; Flags: dontcopy noencryption
Source: "..\artifacts\release\RemoteDebugger.publisher.cer"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\artifacts\release\build-info.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\docs\*.md"; DestDir: "{app}\docs"; Excludes: "VALIDATION*.md"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

; Only the guarded trial commits or rolls back its Start link with the tray.
#ifndef NativeDesktopDir
[Icons]
Name: "{commonprograms}\Remote Debugger"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"
#endif

[Run]
Filename: "{app}\{#LaunchExeName}"; Description: "{cm:LaunchProgram,Remote Debugger}"; Flags: nowait postinstall skipifsilent runasoriginaluser; Check: CanLaunch
Filename: "{app}\{#LaunchExeName}"; Parameters: "--startup"; Flags: nowait postinstall skipifnotsilent runasoriginaluser; Check: CanLaunch

[CustomMessages]
english.InstallerShutdownFailed=The running Remote Debugger application could not be closed before installation.
french.InstallerShutdownFailed=Remote Debugger n’a pas pu être fermé avant l’installation.
spanish.InstallerShutdownFailed=No se pudo cerrar Remote Debugger antes de la instalación.
english.LegacyUninstallFailed=The previous per-user Remote Debugger installation could not be removed.
french.LegacyUninstallFailed=L’ancienne installation utilisateur de Remote Debugger n’a pas pu être supprimée.
spanish.LegacyUninstallFailed=No se pudo eliminar la instalación de usuario anterior de Remote Debugger.
english.SupportSetupFailed=The protected Remote Debugger support service could not be installed or refreshed.
french.SupportSetupFailed=Le service d’assistance protégé de Remote Debugger n’a pas pu être installé ou actualisé.
spanish.SupportSetupFailed=No se pudo instalar o actualizar el servicio de asistencia protegido de Remote Debugger.
#ifdef NativeDesktopDir
english.TrialDesktopOpen=Close Remote Debugger on PC-PATRICE before refreshing or restoring the trial.
french.TrialDesktopOpen=Fermez Remote Debugger sur PC-PATRICE avant de mettre à jour ou de restaurer la version d’essai.
spanish.TrialDesktopOpen=Cierra Remote Debugger en PC-PATRICE antes de actualizar o restaurar la versión de prueba.
#endif
#ifdef RelayProfilePath
english.InternetSetupFailed=Internet setup could not be saved. Run this installer again before using internet support.
french.InternetSetupFailed=La configuration Internet n'a pas pu être enregistrée. Relancez l'installation avant d'utiliser l'assistance Internet.
spanish.InternetSetupFailed=No se pudo guardar la configuración de Internet. Ejecute de nuevo el instalador antes de usar la asistencia por Internet.
#endif

[Code]
var
  PostInstallIncomplete: Boolean;
  UpgradePending: Boolean;
#ifdef NativeDesktopDir
  TrialDesktopOpen: Boolean;
#endif

function GetCurrentProcessId(): Cardinal;
  external 'GetCurrentProcessId@kernel32.dll stdcall';

function FreshInstall(): Boolean;
begin
  { Protected upgrades swap the verified executable under the recovery lock.
    Inno must never overwrite that decision if Setup resumes after timeout. }
  Result := not UpgradePending and not FileExists(ExpandConstant('{app}\{#AppExeName}'));
end;

function CanLaunch(): Boolean;
begin
  Result := not PostInstallIncomplete and not UpgradePending;
end;

function InstallerHelperPath(): String;
begin
  Result := ExpandConstant('{tmp}\RemoteDebugger-InstallerHelper.exe');
  if not FileExists(Result) then ExtractTemporaryFile('RemoteDebugger-InstallerHelper.exe');
#ifdef NativeDesktopDir
  if not FileExists(ExpandConstant('{tmp}\RemoteDebugger-InstallerBuild.json')) then
    ExtractTemporaryFile('RemoteDebugger-InstallerBuild.json');
#endif
end;

function RunInstallerHelper(Arguments: String): Boolean;
var
  ResultCode: Integer;
  Helper: String;
begin
  Helper := InstallerHelperPath();
#ifdef TrialBootstrap
  if Pos('--installer-begin-upgrade ', Arguments) = 1 then
  begin
    ExtractTemporaryFile('RemoteDebugger-TrialBootstrap.exe');
    Helper := ExpandConstant('{tmp}\RemoteDebugger-TrialBootstrap.exe');
  end;
#endif
  Result := Exec(Helper, Arguments, ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, ResultCode);
#ifdef NativeDesktopDir
  TrialDesktopOpen := Result and (ResultCode = 9) and (Pos('--installer-begin-upgrade ', Arguments) = 1);
#endif
  if Result then Result := ResultCode = 0;
end;

procedure AbortUpgrade();
begin
  if UpgradePending then
  begin
    if RunInstallerHelper('--installer-abort-upgrade ' + IntToStr(GetCurrentProcessId())) then UpgradePending := False
    else Log('Upgrade rollback is pending protected recovery.');
  end;
end;

procedure DeinitializeSetup();
begin
  { Inno has finished any file restoration before the guard restores the release. }
  AbortUpgrade();
end;

function CheckInstalledVersion(): String;
var
  InstalledPath: String;
  InstalledMS, InstalledLS, CandidateMS, CandidateLS: Cardinal;
begin
  Result := '';
  InstalledPath := ExpandConstant('{autopf}\RemoteDebugger\{#AppExeName}');
#ifdef NativeStandby
#ifdef TrialBootstrap
  if (CompareText(GetComputerNameString, 'PC-YOLANDE2') <> 0) or
#else
  if (CompareText(GetComputerNameString, 'PC-PATRICE') <> 0) or
#endif
     not FileExists(InstalledPath) or
     not FileExists(ExpandConstant('{autopf}\RemoteDebugger\Support\RemoteDebugger.Support.exe')) or
     not FileExists(ExpandConstant('{commonappdata}\RemoteDebugger\Support\platform.json')) or
     not FileExists(ExpandConstant('{autopf}\RemoteDebugger\Updater\RemoteDebugger.Updater.exe')) or
     not FileExists(ExpandConstant('{autopf}\RemoteDebugger\Updater\enrolled.txt')) or
     not FileExists(ExpandConstant('{autopf}\RemoteDebugger\Updater\ready.json')) then
  begin
#ifdef TrialBootstrap
    Result := 'This local trial requires the existing enrolled installation on PC-YOLANDE2.';
#else
    Result := 'This local trial requires the existing enrolled installation on PC-PATRICE.';
#endif
    Exit;
  end;
  if FileExists(ExpandConstant('{autopf}\RemoteDebugger\Updater\applying.json')) then
  begin
    Result := 'Finish the existing Remote Debugger update before installing this local trial.';
    Exit;
  end;
#endif
  if not FileExists(InstalledPath) then Exit;
  if not GetVersionNumbers(InstalledPath, InstalledMS, InstalledLS) or
    not GetVersionNumbers(InstallerHelperPath(), CandidateMS, CandidateLS) then
    Result := 'The installed version could not be verified. Installation was stopped.'
  else if (InstalledMS > CandidateMS) or ((InstalledMS = CandidateMS) and (InstalledLS > CandidateLS)) then
    Result := 'A newer version of Remote Debugger is installed. Downgrades are not allowed.';
end;

function InitializeSetup(): Boolean;
var
  VersionError: String;
begin
  Result := True;
  VersionError := CheckInstalledVersion();
  if VersionError <> '' then
  begin
    SuppressibleMsgBox(VersionError, mbError, MB_OK, IDOK);
    Result := False;
    Exit;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := CheckInstalledVersion();
  if Result <> '' then Exit;
  if CompareText(RemoveBackslashUnlessRoot(WizardDirValue), ExpandConstant('{autopf}\RemoteDebugger')) <> 0 then
  begin
    Result := 'Remote Debugger requires its protected Program Files directory. Remove the /DIR override.';
    Exit;
  end;
  if FileExists(ExpandConstant('{app}\{#AppExeName}')) or
     FileExists(ExpandConstant('{commonappdata}\RemoteDebugger\Support\platform.json')) then
  begin
    if UpgradePending or not RunInstallerHelper('--installer-begin-upgrade ' + IntToStr(GetCurrentProcessId())) then
    begin
      Result := CustomMessage('SupportSetupFailed');
#ifdef NativeDesktopDir
      if TrialDesktopOpen then Result := CustomMessage('TrialDesktopOpen');
#endif
      Exit;
    end;
    UpgradePending := True;
    Exit;
  end;
#ifdef NativeStandby
  Result := CustomMessage('SupportSetupFailed');
#else
  if not RunInstallerHelper('--installer-shutdown') then
  begin
    AbortUpgrade();
    Result := CustomMessage('InstallerShutdownFailed');
  end;
#endif
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ProfilePath: String;
  RequestPipe: String;
  Probe: String;
  ResultCode: Integer;
begin
  if CurStep = ssPostInstall then
  begin
    PostInstallIncomplete := True;
    if UpgradePending then
    begin
      { Existing enrollment and shortcuts stay untouched throughout the trial. }
      if not Exec(ExpandConstant('{app}\{#AppExeName}'),
        '--support-refresh', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
        RaiseException(CustomMessage('SupportSetupFailed'));
      if ResultCode <> 0 then RaiseException(CustomMessage('SupportSetupFailed'));
#ifdef TrialBootstrap
      { An alternate Windows user cannot read the registered owner's protected
        service files. Verify them in Setup and check the desktop as that user. }
      Probe := ExpandConstant('{tmp}\RemoteDebugger-TrialBootstrap.exe');
      if not Exec(Probe, '--verify-machine ' + IntToStr(GetCurrentProcessId()),
        ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
        RaiseException(CustomMessage('SupportSetupFailed') + ' (machine ' + IntToStr(ResultCode) + ')');
      if not ExecAsOriginalUser(ExpandConstant('{app}\RemoteDebugger-TrialDesktopCheck.exe'), '--verify-desktop',
        ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
        RaiseException(CustomMessage('SupportSetupFailed') + ' (desktop ' + IntToStr(ResultCode) + ')');
#else
      Probe := '--installer-check-upgrade';
#ifdef RelayProfilePath
      Probe := Probe + ' "' + ExpandConstant('{app}\RemoteDebugger-Internet.rdrelay') + '"';
#endif
      if not ExecAsOriginalUser(ExpandConstant('{app}\{#AppExeName}'),
        Probe, ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
        RaiseException(CustomMessage('SupportSetupFailed'));
      if ResultCode <> 0 then RaiseException(CustomMessage('SupportSetupFailed'));
#endif
#ifdef NativeDesktopDir
      { Check the new app, desktop, and codecs under the actual Windows user.
        An error here still belongs to the installer's rollback transaction. }
      if not ExecAsOriginalUser(ExpandConstant('{app}\RemoteDebugger.Desktop.exe'),
        'cli verify-desktop-candidate', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
        RaiseException(CustomMessage('SupportSetupFailed') + ' (native desktop)');
#endif
      if not RunInstallerHelper('--installer-commit-upgrade ' + IntToStr(GetCurrentProcessId())) then
        RaiseException(CustomMessage('SupportSetupFailed'));
      UpgradePending := False;
#ifdef NativeStandby
      ExtractTemporaryFile('RemoteDebugger-LAN-Repair.exe');
      if not Exec(ExpandConstant('{tmp}\RemoteDebugger-LAN-Repair.exe'), '', ExpandConstant('{sys}'),
        SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
        RaiseException('Remote Debugger was installed but LAN permission migration failed. Run RemoteDebugger-LAN-Repair.exe.');
#endif
#ifdef AdminCredentialPath
      ApplyControllerMode();
#endif
      PostInstallIncomplete := False;
      Log('Verified the candidate under the original user and committed the protected upgrade.');
      Exit;
    end;
#ifdef NativeStandby
    RaiseException(CustomMessage('SupportSetupFailed'));
#else
    if not ExecAsOriginalUser(ExpandConstant('{app}\{#AppExeName}'),
      '--installer-user-cleanup', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      RaiseException(CustomMessage('LegacyUninstallFailed'));
    if ResultCode <> 0 then RaiseException(CustomMessage('LegacyUninstallFailed'));
#ifdef RelayProfilePath
    ProfilePath := ExpandConstant('{app}\RemoteDebugger-Internet.rdrelay');
    try
      if not ExecAsOriginalUser(ExpandConstant('{app}\{#AppExeName}'),
        'cli internet-import --file "' + ProfilePath + '"',
        ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
        RaiseException(CustomMessage('InternetSetupFailed'));
      if ResultCode <> 0 then
        RaiseException(CustomMessage('InternetSetupFailed'));
      Log('The signed network profile was verified for the current Windows user.');
    finally
      DeleteFile(ProfilePath);
    end;
#endif
    if not ExecAsOriginalUser(ExpandConstant('{app}\{#AppExeName}'),
      '--installer-user-startup', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      RaiseException('Unable to create the original user startup shortcut.');
    if ResultCode <> 0 then RaiseException('Unable to create the original user startup shortcut.');
    RequestPipe := 'RemoteDebugger-Setup-' + ExtractFileName(ExpandConstant('{tmp}'));
    if not ExecAsOriginalUser(ExpandConstant('{app}\{#AppExeName}'),
      '--installer-provision-request "' + RequestPipe + '"', ExpandConstant('{app}'),
      SW_HIDE, ewNoWait, ResultCode) then
      RaiseException(CustomMessage('SupportSetupFailed'));
    if not Exec(ExpandConstant('{app}\{#AppExeName}'),
      '--installer-ensure-support "' + RequestPipe + '"',
      ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      RaiseException(CustomMessage('SupportSetupFailed'));
    if ResultCode <> 0 then RaiseException(CustomMessage('SupportSetupFailed'));
    Log('Program Files installation and protected support service setup completed.');
#ifdef AdminCredentialPath
    ApplyControllerMode();
#endif
    PostInstallIncomplete := False;
#endif
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  if PostInstallIncomplete then Result := 9 else Result := 0;
end;

function InitializeUninstall(): Boolean;
var
  ResultCode: Integer;
#ifdef NativeStandby
  Policy, Rules: Variant;
#endif
begin
  Result := Exec(ExpandConstant('{app}\{#AppExeName}'), '--support-uninstall', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := Result and (ResultCode = 0);
#ifdef NativeStandby
  if Result then
  begin
    Policy := CreateOleObject('HNetCfg.FwPolicy2');
    Rules := Policy.Rules;
    Rules.Remove('Remote Debugger - Migrated LAN TCP');
    Rules.Remove('Remote Debugger - Migrated LAN UDP');
  end;
#endif
  if not Result then SuppressibleMsgBox('Protected support could not be removed. Finish any active update and retry uninstall.', mbError, MB_OK, IDOK);
end;
