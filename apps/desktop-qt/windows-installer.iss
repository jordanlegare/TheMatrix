#ifndef AppVersion
  #error AppVersion is required
#endif
#ifndef SourceDir
  #error SourceDir is required
#endif
[Setup]
AppId={{82B71B13-5DB7-4CBA-9F72-A3CA01663C85}
AppName=TheMatrix Qt
AppVersion={#AppVersion}
AppPublisher=TheMatrix
AppPublisherURL=https://github.com/jordanlegare/TheMatrix
DefaultDirName={localappdata}\Programs\TheMatrixQt
DefaultGroupName=TheMatrix Qt
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputBaseFilename=thematrix-qt-{#AppVersion}-windows-x86_64-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=assets\thematrix-qt-panda.ico
UninstallDisplayIcon={app}\thematrix-qt.exe
CloseApplications=yes
[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
[Icons]
Name: "{group}\TheMatrix Qt"; Filename: "{app}\thematrix-qt.exe"; WorkingDir: "{app}"; IconFilename: "{app}\thematrix-qt.exe"; IconIndex: 0
Name: "{autodesktop}\TheMatrix Qt"; Filename: "{app}\thematrix-qt.exe"; WorkingDir: "{app}"; IconFilename: "{app}\thematrix-qt.exe"; IconIndex: 0; Tasks: desktopicon
[Run]
Filename: "{app}\thematrix-qt.exe"; Description: "Launch TheMatrix Qt"; Flags: nowait postinstall skipifsilent unchecked
