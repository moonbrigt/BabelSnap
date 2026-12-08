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
RestartApplications=no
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
