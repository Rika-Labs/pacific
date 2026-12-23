#ifndef AppVersion
  #error AppVersion must be defined (/DAppVersion=x.y.z)
#endif
#ifndef Arch
  #error Arch must be defined (/DArch=x86_64 or /DArch=aarch64)
#endif
#ifndef PackageDir
  #error PackageDir must be defined (/DPackageDir=<staged package directory>)
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef FileVersion
  #define FileVersion AppVersion
#endif

#if Arch == "aarch64"
  #define ArchAllowed "arm64"
#else
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{AD5DEC34-E254-467B-8F24-8127EBAF4DA6}
AppName=Pacific
AppVersion={#AppVersion}
AppVerName=Pacific {#AppVersion}
AppPublisher=Pacific
AppPublisherURL=https://pacific.rikalabs.sh
AppSupportURL=https://github.com/rika-labs/pacific/issues
AppUpdatesURL=https://github.com/rika-labs/pacific/releases
VersionInfoVersion={#FileVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\Pacific
DisableProgramGroupPage=yes
DisableDirPage=auto
DisableReadyPage=yes
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=pacific-{#AppVersion}-windows-{#Arch}-setup
SetupIconFile=pacific.ico
UninstallDisplayIcon={app}\pacific.exe
UninstallDisplayName=Pacific
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
; Inno Setup 6.7+ turns on Windows' RedirectionGuard for Setup, and a
; per-user Setup passes it to the pacific.exe it opens from the finish page,
; then to the engine and every agent. None of them can then follow a junction
; or symlink the user made, such as skills linked into ~/.claude/skills
; (error 448, "untrusted mount point"), and in-app updates keep it.
RedirectionGuard=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#PackageDir}\pacific.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\pacific-update.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PackageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs
#ifdef Zgx
Source: "{#PackageDir}\beta\*"; DestDir: "{app}\beta"; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
Name: "{autoprograms}\Pacific"; Filename: "{app}\pacific.exe"
Name: "{autodesktop}\Pacific"; Filename: "{app}\pacific.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\pacific"; ValueType: string; ValueName: ""; ValueData: "URL:Pacific"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\pacific"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\pacific\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\pacific.exe"",0"
Root: HKCU; Subkey: "Software\Classes\pacific\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\pacific.exe"" ""%1"""

[Run]
Filename: "{app}\pacific.exe"; Description: "{cm:LaunchProgram,Pacific}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\pacific.exe.old"
Type: files; Name: "{app}\.pacific-update-incoming.exe"
Type: filesandordirs; Name: "{app}\.pacific-update-*"
Type: files; Name: "{app}\.pacific-completing.lock"
Type: files; Name: "{app}\pacific-version"
Type: filesandordirs; Name: "{app}\beta"
