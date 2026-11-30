; Hotaru's Windows installer (Inno Setup 6), made from the folder bundle.ps1 builds.
; Build it with installer.ps1, which passes the version and the folder:
;
;   cd native
;   powershell -ExecutionPolicy Bypass -File packaging\windows\installer.ps1
;
; First page: Install (for this Windows user, no admin; updates install over it; uninstall from
; Settings > Apps) or Portable (unpacked into a folder you pick; settings stay in that folder;
; nothing in the registry, no uninstaller). Then: Start menu and desktop shortcuts.

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z (installer.ps1 does)
#endif
#ifndef SourceDir
  #error Pass /DSourceDir=<the folder bundle.ps1 made> (installer.ps1 does)
#endif

[Setup]
; never change: it's how Windows recognises an update of the same app
AppId={{4BFB98A9-85A0-49A5-A376-B85E1068BB65}
AppName=hotaru
AppVersion={#AppVersion}
AppVerName=hotaru {#AppVersion}
AppPublisher=kleemxnn
AppPublisherURL=https://github.com/kleemxnn/hotaru
AppSupportURL=https://github.com/kleemxnn/hotaru/issues
; for this user only: no admin prompt ({autopf} is %LOCALAPPDATA%\Programs here)
PrivilegesRequired=lowest
DefaultDirName={autopf}\Hotaru
DisableDirPage=no
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=hotaru-setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile=hotaru.ico
; a portable copy has no uninstaller and leaves nothing in the registry
Uninstallable=not IsPortable
CreateUninstallRegKey=not IsPortable
UninstallDisplayName=hotaru
UninstallDisplayIcon={app}\hotaru.exe
; an update closes a running Hotaru first (and offers to start it again at the end)
CloseApplications=yes

[Tasks]
Name: "startmenu"; Description: "Add hotaru to the Start menu"
Name: "desktopicon"; Description: "Add a shortcut on the desktop"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[InstallDelete]
; installing over the version that was still called Telinha (same app: same AppId)
Type: files; Name: "{app}\telinha.exe"
Type: files; Name: "{userprograms}\Telinha.lnk"
Type: files; Name: "{userdesktop}\Telinha.lnk"

[Icons]
Name: "{userprograms}\hotaru"; Filename: "{app}\hotaru.exe"; Tasks: startmenu
Name: "{userdesktop}\hotaru"; Filename: "{app}\hotaru.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\hotaru.exe"; Description: "Open hotaru now"; Flags: nowait postinstall skipifsilent
; an update from inside hotaru runs this quietly: open hotaru again when it's done
Filename: "{app}\hotaru.exe"; Flags: nowait; Check: WizardSilent

[UninstallDelete]
; GStreamer's plugin list, rebuilt on the next start anyway (your settings in %APPDATA% stay)
Type: filesandordirs; Name: "{localappdata}\hotaru"
Type: filesandordirs; Name: "{localappdata}\telinha"

[Code]
var
  ModePage: TInputOptionWizardPage;
  InstallDir: String;

function IsPortable: Boolean;
begin
  Result := (ModePage <> nil) and (ModePage.SelectedValueIndex = 1);
end;

procedure InitializeWizard;
begin
  ModePage := CreateInputOptionPage(wpWelcome,
    'Install or portable?', 'How do you want hotaru on this PC?',
    'Pick one, then click Next.', True, False);
  ModePage.Add('Install (recommended): for this Windows user, no admin needed. Updates install over it, and you can uninstall it from Settings > Apps.');
  ModePage.Add('Portable: unpack into a folder you choose (a USB stick works). Its settings stay in that folder; nothing is installed and there is no uninstaller.');
  ModePage.SelectedValueIndex := 0;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = ModePage.ID then begin
    // the folder page comes next: suggest a fitting place for each choice
    if InstallDir = '' then
      InstallDir := WizardForm.DirEdit.Text;
    if IsPortable then
      WizardForm.DirEdit.Text := ExpandConstant('{userdocs}\Hotaru Portable')
    else
      WizardForm.DirEdit.Text := InstallDir;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Marker: String;
begin
  if CurStep = ssPostInstall then begin
    // hotaru.exe looks for this file to keep its settings next to itself (see util.rs)
    Marker := ExpandConstant('{app}\portable.txt');
    if IsPortable then
      SaveStringToFile(Marker, 'This copy of hotaru is portable: it keeps its settings in this folder.' + #13#10, False)
    else
      DeleteFile(Marker);
  end;
end;
