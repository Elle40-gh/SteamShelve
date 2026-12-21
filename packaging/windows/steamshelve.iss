; Builds the per-user installer. The install folder is fixed: synced shortcuts store
; the path of steamshelve.exe, so an update must install over the same folder.
; Usage: iscc /DVersion=<version> /DNumericVersion=<x.y.z> /DBinDir=<release folder> /DOutDir=<dist> steamshelve.iss

[Setup]
; Keep AppId unchanged: Windows uses it to find the installed version for updates.
AppId={{85FA84B8-513B-4B9F-BFE8-EAA68DAC50F4}
AppName=SteamShelve
AppVersion={#Version}
; The file version must be numeric: `0.5.0-rc.1` gives `0.5.0`.
VersionInfoVersion={#NumericVersion}
AppPublisher=SteamShelve
DefaultDirName={localappdata}\Programs\SteamShelve
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutDir}
OutputBaseFilename=steamshelve-{#Version}-windows-x86_64-setup
SetupIconFile=..\..\assets\steamshelve.ico
UninstallDisplayIcon={app}\steamshelve.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Files]
Source: "{#BinDir}\steamshelve.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\steamshelve-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\SteamShelve"; Filename: "{app}\steamshelve.exe"

[Run]
Filename: "{app}\steamshelve.exe"; Description: "Open SteamShelve"; Flags: nowait postinstall skipifsilent
