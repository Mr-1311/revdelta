; The Windows installer, built with Inno Setup 6 from the repository's top:
;
;   iscc script\windows-installer.iss
;   iscc /DExe=target\x86_64-pc-windows-msvc\release\revdelta.exe /DOutputName=RevDelta-1.2.3-windows-x86_64-setup script\windows-installer.iss
;
; It installs for the current user (%LOCALAPPDATA%\Programs\RevDelta, no
; administrator needed; the first page offers everyone instead), adds RevDelta
; to the Start menu and to Apps, and can add a desktop icon and "Open in
; RevDelta" to folders' right-click menu. The version is the exe's own, which
; build.rs takes from Cargo.toml. Settings in %APPDATA%\RevDelta stay on
; uninstall.

#ifndef Exe
  #define Exe "target\release\revdelta.exe"
#endif
; The updater's files (script/updater-files.sh writes them), installed
; beside the exe as nsh\.
#ifndef Nsh
  #define Nsh "dist\nsh"
#endif
#define AppVersion GetStringFileInfo(AddBackslash(SourcePath) + "..\" + Exe, "ProductVersion")
#if AppVersion == ""
  #error "No version in the exe: build it first (build.rs puts the version in it)"
#endif
; The file's version must be numbers only: 1.2.3.0 for 1.2.3-rc.1 too.
#define NumericVersion GetVersionNumbersString(AddBackslash(SourcePath) + "..\" + Exe)
#ifndef OutputName
  #define OutputName "RevDelta-" + AppVersion + "-windows-x86_64-setup"
#endif

[Setup]
; Never change it: it is how an update finds the installed app.
AppId={{6F0B7C1E-5D2A-4E8B-9C3F-2A7D1E4B8C90}
AppName=RevDelta
AppVersion={#AppVersion}
AppVerName=RevDelta {#AppVersion}
AppPublisher=Metin Ur
AppPublisherURL=https://github.com/Mr-1311/revdelta
AppSupportURL=https://github.com/Mr-1311/revdelta/issues
AppUpdatesURL=https://github.com/Mr-1311/revdelta/releases
VersionInfoVersion={#NumericVersion}
VersionInfoProductTextVersion={#AppVersion}
SourceDir=..
OutputDir=dist
OutputBaseFilename={#OutputName}
DefaultDirName={autopf}\RevDelta
DefaultGroupName=RevDelta
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
SetupIconFile=assets\RevDelta.ico
UninstallDisplayIcon={app}\revdelta.exe
UninstallDisplayName=RevDelta
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
; An update closes a running RevDelta first, and opens it again after.
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "openfolder"; Description: "Add ""Open in RevDelta"" to folders' right-click menu"; GroupDescription: "Explorer:"

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "revdelta.exe"; Flags: ignoreversion
Source: "LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Nsh}\*"; DestDir: "{app}\nsh"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\RevDelta"; Filename: "{app}\revdelta.exe"; Comment: "A fast, lightweight git diff viewer and client"
Name: "{autodesktop}\RevDelta"; Filename: "{app}\revdelta.exe"; Tasks: desktopicon

[Registry]
; HKA: the user's own keys for a per-user install, the machine's for everyone.
Root: HKA; Subkey: "Software\Classes\Directory\shell\RevDelta"; ValueType: string; ValueName: ""; ValueData: "Open in RevDelta"; Tasks: openfolder; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Directory\shell\RevDelta"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\revdelta.exe"",0"; Tasks: openfolder
Root: HKA; Subkey: "Software\Classes\Directory\shell\RevDelta\command"; ValueType: string; ValueName: ""; ValueData: """{app}\revdelta.exe"" ""%1"""; Tasks: openfolder
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\RevDelta"; ValueType: string; ValueName: ""; ValueData: "Open in RevDelta"; Tasks: openfolder; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\RevDelta"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\revdelta.exe"",0"; Tasks: openfolder
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\RevDelta\command"; ValueType: string; ValueName: ""; ValueData: """{app}\revdelta.exe"" ""%V"""; Tasks: openfolder

[Run]
Filename: "{app}\revdelta.exe"; Description: "{cm:LaunchProgram,RevDelta}"; Flags: nowait postinstall skipifsilent
