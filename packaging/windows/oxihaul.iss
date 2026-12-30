; SPDX-License-Identifier: GPL-3.0-or-later
;
; The installer, for the current user only and without admin rights. build.ps1
; builds it with Inno Setup 7.
;
; Oxihaul runs it to update itself: silently, with /UPDATE, and with /PORTABLE
; for a portable copy, which gets the new programs and nothing else.

#ifndef AppVersion
  #error Pass -dAppVersion=<the workspace's version>
#endif
#ifndef SourceDir
  #error Pass -dSourceDir=<the folder with the programs and the licences>
#endif

#define Assets "..\..\crates\app\assets\"

[Setup]
AppId={{5E0B2C1D-7A5F-4C0E-9B57-2D7E1B6A9C34}
AppName=Oxihaul
AppVersion={#AppVersion}
AppVerName=Oxihaul {#AppVersion}
AppPublisher=ItsGaiJ
AppPublisherURL=https://github.com/ItsGaiJ/oxihaul
AppSupportURL=https://github.com/ItsGaiJ/oxihaul/issues
AppUpdatesURL=https://github.com/ItsGaiJ/oxihaul/releases
AppCopyright=Copyright © 2026 ItsGaiJ
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Oxihaul
VersionInfoDescription=Oxihaul setup
SetupArchitecture=x64
MinVersion=10.0
PrivilegesRequired=lowest
DefaultDirName={autopf}\Oxihaul
DisableProgramGroupPage=yes
Uninstallable=not IsPortable
CreateUninstallRegKey=not IsPortable
; The code ends Oxihaul first and starts it again after. Windows only closes
; what is still left then.
CloseApplications=yes
RestartApplications=no
ShowLanguageDialog=auto
WizardStyle=modern dynamic
WizardSmallImageFile={#Assets}icon.png
SetupIconFile={#Assets}icon.ico
UninstallDisplayIcon={app}\oxihaul.exe
UninstallDisplayName=Oxihaul
OutputBaseFilename=oxihaul-{#AppVersion}-setup
Compression=lzma2/max
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"

[CustomMessages]
en.StillRunning=Oxihaul didn't end. Choose Quit in the menu of its icon in the notification area, then try again.
fr.StillRunning=Oxihaul ne s'est pas fermé. Choisissez Quitter dans le menu de son icône, dans la zone de notification, puis réessayez.
en.Removed=Oxihaul is removed. The files you downloaded stay where they are.
fr.Removed=Oxihaul est supprimé. Les fichiers que vous avez téléchargés restent à leur place.
en.DeleteData=Also delete the settings and the list of downloads. Unfinished downloads can't be continued then.
fr.DeleteData=Supprimer aussi les réglages et la liste des téléchargements. Ceux qui ne sont pas terminés ne pourront plus continuer.

[Files]
Source: "{#SourceDir}\oxihaul.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\oxihaul-bridge.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\oxihaul-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\THIRD-PARTY-LICENSES.html"; DestDir: "{app}"; Flags: ignoreversion

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked; Check: not IsPortable

[Icons]
Name: "{autoprograms}\Oxihaul"; Filename: "{app}\oxihaul.exe"; WorkingDir: "{app}"; Check: not IsPortable
Name: "{autodesktop}\Oxihaul"; Filename: "{app}\oxihaul.exe"; WorkingDir: "{app}"; Tasks: desktopicon; Check: not IsPortable

[Run]
; Firefox can hand over downloads even before Oxihaul has started once.
Filename: "{app}\oxihaul.exe"; Parameters: "--register"; Flags: runhidden; Check: not IsPortable
Filename: "{app}\oxihaul.exe"; Description: "{cm:LaunchProgram,Oxihaul}"; Flags: nowait postinstall skipifsilent; Check: OfferToStart

[Code]
var
  WasRunning: Boolean;

function HasOption(const Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Name) = 0 then
      Result := True;
end;

function IsPortable: Boolean;
begin
  Result := HasOption('/PORTABLE');
end;

function WqlString(const Text: String): String;
begin
  Result := Text;
  StringChangeEx(Result, '\', '\\', True);
  StringChangeEx(Result, '''', '\''', True);
  Result := '''' + Result + '''';
end;

{ Whether the program at this path runs. }
function IsRunning(const Path: String): Boolean;
var
  Locator, Service, Found: Variant;
begin
  Result := False;
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Service := Locator.ConnectServer('.', 'root\CIMV2');
    Found := Service.ExecQuery('SELECT ProcessId FROM Win32_Process WHERE ExecutablePath = ' + WqlString(Path));
    Result := Found.Count > 0;
  except
    Log('Cannot list the processes: ' + GetExceptionMessage);
  end;
end;

{ Waits until it ends. Returns -1 if it can't start. }
function RunHidden(const Path, Params: String): Integer;
begin
  if not Exec(Path, Params, ExtractFileDir(Path), SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
  Log(Format('%s %s: exit code %d', [Path, Params, Result]));
end;

{ Ends Oxihaul in a folder, and waits for a bridge that still talks to Firefox. }
function EndApp(const Folder, How: String): Boolean;
var
  I: Integer;
begin
  if IsRunning(Folder + '\oxihaul.exe') then
    RunHidden(Folder + '\oxihaul.exe', How);
  for I := 1 to 40 do
  begin
    Result := not IsRunning(Folder + '\oxihaul.exe') and not IsRunning(Folder + '\oxihaul-bridge.exe');
    if Result then
      Exit;
    Sleep(250);
  end;
end;

{ Its downloads go on when it starts again. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Folder: String;
begin
  Result := '';
  Folder := ExpandConstant('{app}');
  WasRunning := IsRunning(Folder + '\oxihaul.exe');
  if not EndApp(Folder, '--suspend') then
    Result := CustomMessage('StillRunning');
end;

function OfferToStart: Boolean;
begin
  Result := not WasRunning;
end;

{ Also after a failed or cancelled setup: the old programs are still there. }
procedure DeinitializeSetup;
var
  Folder, Params: String;
  Code: Integer;
begin
  if WasRunning then
  begin
    Folder := ExpandConstant('{app}');
    Params := '';
    if WizardSilent and not HasOption('/UPDATE') then
      Params := '--tray';
    Exec(Folder + '\oxihaul.exe', Params, Folder, SW_SHOWNORMAL, ewNoWait, Code);
  end;
end;

{ One box without a tick, so deleting takes a decision. }
function WantsDataDeleted: Boolean;
var
  Form: TSetupForm;
  Text: TNewStaticText;
  Box: TNewCheckBox;
  BoxText: TNewStaticText;
  Button: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(400), ScaleY(150), False, False);
  try
    Form.Caption := 'Oxihaul';
    Text := TNewStaticText.Create(Form);
    Text.Parent := Form;
    Text.Left := ScaleX(16);
    Text.Top := ScaleY(16);
    Text.Width := Form.ClientWidth - ScaleX(32);
    Text.WordWrap := True;
    Text.AutoSize := True;
    Text.Caption := CustomMessage('Removed');

    Box := TNewCheckBox.Create(Form);
    Box.Parent := Form;
    Box.Left := ScaleX(16);
    Box.Top := Text.Top + Text.Height + ScaleY(14);
    Box.Width := ScaleX(18);
    Box.Height := ScaleY(18);

    { The box's own text can't wrap. }
    BoxText := TNewStaticText.Create(Form);
    BoxText.Parent := Form;
    BoxText.Left := Box.Left + Box.Width + ScaleX(4);
    BoxText.Top := Box.Top + ScaleY(1);
    BoxText.Width := Form.ClientWidth - BoxText.Left - ScaleX(16);
    BoxText.WordWrap := True;
    BoxText.AutoSize := True;
    BoxText.Caption := CustomMessage('DeleteData');
    BoxText.FocusControl := Box;

    Button := TNewButton.Create(Form);
    Button.Parent := Form;
    Button.Width := ScaleX(80);
    Button.Height := ScaleY(24);
    Button.Left := Form.ClientWidth - Button.Width - ScaleX(16);
    Button.Top := BoxText.Top + BoxText.Height + ScaleY(16);
    Button.Caption := SetupMessage(msgButtonOK);
    Button.ModalResult := mrOk;
    Button.Default := True;
    Form.ClientHeight := Button.Top + Button.Height + ScaleY(14);
    Form.ActiveControl := Button;
    Result := (Form.ShowModal = mrOk) and Box.Checked;
  finally
    Form.Free;
  end;
end;

{ First what Oxihaul set outside its folder, while it can still say what that
  was. Then the question about its data, never in a silent uninstall. Nothing
  here knows where the downloads are. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Folder, Data: String;
begin
  Folder := ExpandConstant('{app}');
  if CurUninstallStep = usUninstall then
  begin
    if not EndApp(Folder, '--quit') and not UninstallSilent then
    begin
      MsgBox(CustomMessage('StillRunning'), mbError, MB_OK);
      Abort;
    end;
    RunHidden(Folder + '\oxihaul.exe', '--unregister');
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    { The same folder as in crates/platform. }
    Data := ExpandConstant('{userappdata}\Oxihaul');
    if not UninstallSilent and DirExists(Data) then
      if WantsDataDeleted then
        DelTree(Data, True, True, True);
  end;
end;
