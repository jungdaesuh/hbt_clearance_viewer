; Inno Setup script for the HBT Clearance Viewer.
; Compiled by tools/package_windows.ps1, which passes the version:
;     ISCC.exe /DMyAppVersion=0.1.0 tools\windows_installer.iss
; Compile standalone with a default version by opening this file in the Inno
; Setup IDE (uses the fallback below).

#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif
; Target CPU: "arm64" (native on an ARM64 Windows host) or "x64". Passed by
; package_windows.ps1 via /DMyArch=...; defaults to the machine that compiles.
#ifndef MyArch
  #define MyArch "x64"
#endif
; Map to an Inno architecture identifier. "x64compatible" lets an x64 build
; install on both x64 Windows (native) and ARM64 Windows (x64 emulation); bare
; "x64" means x64-OS-only and would refuse to install on ARM64.
#if MyArch == "arm64"
  #define ArchId "arm64"
#else
  #define ArchId "x64compatible"
#endif

#define MyAppName "HBT Clearance Viewer"
#define MyAppExeName "hbt-clearance-viewer.exe"
#define MyAppPublisher "Columbia University"
; {#SourcePath} is the directory containing this .iss (tools\); the repo root is
; its parent, so staged files and the output dir are addressed relative to it.
#define RepoRoot AddBackslash(SourcePath) + ".."

[Setup]
; A stable, unique GUID keeps upgrades/uninstalls tied to the same app across
; versions. Generate your own once (Inno IDE: Tools > Generate GUID) and paste it
; here, then never change it.
AppId={{6C4B2E1A-8F3D-4A7C-9B1E-2D5A7F0C9E14}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir={#RepoRoot}\dist\windows
OutputBaseFilename=HBT-Clearance-Viewer-{#MyAppVersion}-{#MyArch}-Setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; Restrict to the CPU the binary was compiled for (see ArchId mapping above).
ArchitecturesAllowed={#ArchId}
ArchitecturesInstallIn64BitMode={#ArchId}
; Uncomment once you add an .ico:
; SetupIconFile={#RepoRoot}\assets\app.ico

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Everything staged by package_windows.ps1: the exe and its assets\ tree.
Source: "{#RepoRoot}\dist\windows\app\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
