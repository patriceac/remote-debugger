; Included only by private packages. The file is the password-protected
; recovery envelope. All profile operations run as the initiating user.
[Tasks]
Name: "controller"; Description: "{cm:ControllerMode}"; GroupDescription: "{cm:ControllerScope}"; Flags: unchecked; Check: not WizardSilent

[CustomMessages]
english.ControllerMode=Enable controller mode
english.ControllerScope=Current Windows user only
english.ControllerError=Could not configure controller mode for the current Windows user.
french.ControllerMode=Activer le mode contrôleur
french.ControllerScope=Utilisateur Windows actuel uniquement
french.ControllerError=Impossible de configurer le mode contrôleur pour l’utilisateur Windows actuel.
spanish.ControllerMode=Activar el modo controlador
spanish.ControllerScope=Solo para el usuario actual de Windows
spanish.ControllerError=No se pudo configurar el modo controlador para el usuario actual de Windows.

[Files]
; The original user may not have access to the elevated installer's temp folder.
#ifndef CredentialDir
  #define CredentialDir "{app}"
#endif
Source: "{#AdminCredentialPath}"; DestDir: "{#CredentialDir}"; DestName: "RemoteDebugger-Admin.rdadmin"; Flags: ignoreversion deleteafterinstall; Tasks: controller; Check: NeedsControllerCredential

[Code]
var
  ControllerInitialized, ControllerEnabled: Boolean;

function ControllerApp(): String;
begin
  Result := ExpandConstant('{commonpf64}\RemoteDebugger\RemoteDebugger.exe');
end;

function ControllerCommand(Arguments: String): Integer;
begin
  if not ExecAsOriginalUser(ControllerApp(), Arguments, ExtractFileDir(ControllerApp()),
    SW_HIDE, ewWaitUntilTerminated, Result) then
    RaiseException(CustomMessage('ControllerError'));
end;

procedure CurPageChanged(CurPageID: Integer);
var
  Status: Integer;
begin
  if WizardSilent or ControllerInitialized or (CurPageID <> wpSelectTasks) then Exit;
  if FileExists(ControllerApp()) then
  begin
    Status := ControllerCommand('cli admin-status');
    if (Status <> 0) and (Status <> 1) then RaiseException(CustomMessage('ControllerError'));
    ControllerEnabled := Status = 0;
  end;
  if ControllerEnabled then WizardSelectTasks('controller')
  else WizardSelectTasks('!controller');
  ControllerInitialized := True;
end;

function NeedsControllerCredential(): Boolean;
begin
  Result := ControllerInitialized and not WizardSilent and not ControllerEnabled;
end;

procedure ApplyControllerMode();
var
  Credential: String;
begin
  if WizardSilent or not ControllerInitialized then Exit;
  if WizardIsTaskSelected('controller') then
  begin
    if ControllerEnabled then Exit;
    Credential := ExpandConstant('{#CredentialDir}\RemoteDebugger-Admin.rdadmin');
    try
      if ControllerCommand('cli admin-import --file "' + Credential + '"') <> 0 then
        RaiseException(CustomMessage('ControllerError'));
    finally
      DeleteFile(Credential);
    end;
  end
  else if ControllerEnabled then
  begin
    if ControllerCommand('cli admin-disable') <> 0 then RaiseException(CustomMessage('ControllerError'));
  end;
end;
