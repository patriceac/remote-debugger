; Change one user's role on an installed PC without replacing the receiver.
#ifndef AdminCredentialPath
  #error Protected controller credential required
#endif
[Setup]
AppName=Remote Debugger
AppVersion={#AppVersion}
SetupMutex=Global\RemoteDebugger.Setup.B12489BE-DF12-4DD2-AFD4-FB82B032BE05
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CreateAppDir=no
Uninstallable=no
UsePreviousTasks=no
UsePreviousLanguage=no
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage
CloseApplications=no
WizardStyle=modern
OutputDir=..\artifacts\installer
OutputBaseFilename=RemoteDebugger-{#AppVersion}-Controller-Setup
SetupIconFile=..\src\RemoteDebugger\Assets\RemoteDebugger.ico
VersionInfoVersion={#AppVersion}
VersionInfoDescription=Remote Debugger controller settings

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

#define CredentialDir "{tmp}"
#include "ControllerMode.iss"

[Code]
function InitializeSetup(): Boolean;
begin
  Result := not WizardSilent and FileExists(ControllerApp());
  if not Result then SuppressibleMsgBox(CustomMessage('ControllerError'), mbError, MB_OK, IDOK);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if CurStep <> ssPostInstall then Exit;
  ApplyControllerMode();
  if NeedsControllerCredential() and WizardIsTaskSelected('controller') then
    if not ExecAsOriginalUser(ControllerApp(), '--admin-setup', ExtractFileDir(ControllerApp()),
      SW_SHOWNORMAL, ewNoWait, Code) then RaiseException(CustomMessage('ControllerError'));
end;
