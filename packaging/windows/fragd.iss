; FRAGD Windows installer (Inno Setup 6).
#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\build\desktop\Release"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{7E4B6F0E-6F4C-4B7A-9E2D-3F2A1C8D5B41}
AppName=FRAGD
AppVersion={#MyAppVersion}
AppVerName=FRAGD {#MyAppVersion}
AppPublisher=Zeax
AppPublisherURL=https://fragd.org
AppSupportURL=https://fragd.org
AppUpdatesURL=https://github.com/JetArndt/fragd/releases
DefaultDirName={localappdata}\Programs\FRAGD
DefaultGroupName=FRAGD
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=fragd-{#MyAppVersion}-windows-setup-x64
SetupIconFile=..\..\apps\desktop\assets\fragd.ico
UninstallDisplayIcon={app}\fragd.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
DisableWelcomePage=no
LicenseFile=..\..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\fragd.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\fragd_core.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\web\*"; DestDir: "{app}\web"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\FRAGD"; Filename: "{app}\fragd.exe"; IconFilename: "{app}\fragd.exe"
Name: "{autodesktop}\FRAGD"; Filename: "{app}\fragd.exe"; IconFilename: "{app}\fragd.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\fragd.exe"; Description: "Launch FRAGD"; Flags: nowait postinstall skipifsilent
