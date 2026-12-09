#ifndef AppVersion
  #error "Pass /DAppVersion=<version> to ISCC."
#endif
#ifndef StageDir
  #error "Pass /DStageDir=<absolute staging directory> to ISCC."
#endif
#ifndef ChineseMessages
  #define ChineseMessages "compiler:Languages\ChineseSimplified.isl"
#endif

[Setup]
AppId={{BB63E7DB-FCC7-46D8-B3CB-77C15B6BFB0E}
AppName=BabelSnap
AppVersion={#AppVersion}
DefaultDirName={autopf}\BabelSnap
DefaultGroupName=BabelSnap
DisableDirPage=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=BabelSnap-Setup-v{#AppVersion}-x64
SetupIconFile=..\..\crates\bs-app\assets\icon.ico
UninstallDisplayIcon={app}\BabelSnap.exe
; The app's single-instance guard uses a scoped named pipe. Restart Manager closes
; tray and foreground instances that hold the executable or the OCR runtime.
CloseApplications=yes
CloseApplicationsFilter=BabelSnap.exe,onnxruntime.dll
RestartApplications=yes
WizardStyle=modern
SolidCompression=yes

[Languages]
; On Inno Setup 6, pass /DChineseMessages=<path to the Simplified Chinese .isl> if absent.
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "{#ChineseMessages}"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#StageDir}\BabelSnap.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\onnxruntime.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\msvcp140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\msvcp140_1.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\vcruntime140_1.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE-ONNXRUNTIME.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\BabelSnap"; Filename: "{app}\BabelSnap.exe"
Name: "{autodesktop}\BabelSnap"; Filename: "{app}\BabelSnap.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\BabelSnap.exe"; Description: "{cm:LaunchProgram,BabelSnap}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\BabelSnap.exe"; Parameters: "{code:UpdateLaunchArguments}"; Flags: nowait skipifnotsilent runasoriginaluser; Check: IsInAppUpdate

[Code]
function OpenProcess(access: Cardinal; inheritHandle: Boolean; processId: Cardinal): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(handle: THandle; milliseconds: Cardinal): Cardinal;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';

function IsInAppUpdate: Boolean;
begin
  Result := ExpandConstant('{param:BABELSNAPPID|0}') <> '0';
end;

function UpdateLaunchArguments(Param: String): String;
var
  Root, TrailingSlashes: String;
  I: Integer;
begin
  Result := '';
  if not IsInAppUpdate then
    Exit;
  Root := ExpandConstant('{param:BABELSNAPDATAROOT|}');
  if Pos('"', Root) > 0 then
    Exit;
  if ExpandConstant('{param:BABELSNAPISOLATED|0}') = '1' then
    Result := '--isolated';
  if Root <> '' then
  begin
    if Result <> '' then
      Result := Result + ' ';
    { Double trailing backslashes for the Windows app's argv parser. }
    I := Length(Root);
    TrailingSlashes := '';
    while I > 0 do
    begin
      if Root[I] <> '\' then
        Break;
      TrailingSlashes := TrailingSlashes + '\';
      I := I - 1;
    end;
    Result := Result + '--data-root "' + Root + TrailingSlashes + '"';
  end;
end;

function InitializeSetup: Boolean;
var
  Pid: Integer;
  AppHandle: THandle;
begin
  Result := True;
  Pid := StrToIntDef(ExpandConstant('{param:BABELSNAPPID|0}'), 0);
  if Pid <= 0 then
    Exit;
  AppHandle := OpenProcess($00100000, False, Pid);
  if AppHandle <> 0 then
  begin
    Result := WaitForSingleObject(AppHandle, 20000) = 0;
    CloseHandle(AppHandle);
  end;
end;
