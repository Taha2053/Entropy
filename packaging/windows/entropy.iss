; Entropy Windows installer (Inno Setup 6).
; Compile via scripts/build-windows-installer.sh, which passes:
;   /DPrefix=<staged install tree>  /DAppVersion=<x.y.z>  /DOutDir=<dir>
#ifndef Prefix
  #error Prefix must be defined: /DPrefix=Z:\path\to\prefix-tree
#endif
#ifndef AppVersion
  #error AppVersion must be defined: /DAppVersion=x.y.z
#endif
#ifndef OutDir
  #error OutDir must be defined: /DOutDir=Z:\path\to\out
#endif

#define AppName "Entropy"
#define AppExe "bin\entropy.exe"

[Setup]
AppId={{7B0E4A52-3C1D-4F6A-9A8B-5E2D91C7F3A4}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Entropy
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
WizardStyle=modern
SetupIconFile={#SourcePath}entropy.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
; ultra64 needs a 64-bit compiler; the 32-bit ISCC under wine runs out of memory.
Compression=lzma2/ultra
SolidCompression=yes
CloseApplications=yes
RestartApplications=no
LicenseFile={#Prefix}\share\licenses\entropy\LICENSE
OutputDir={#OutDir}
OutputBaseFilename=Entropy-{#AppVersion}-x64-setup

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Prefix}\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Entropy"; ValueData: """{app}\bin\entropy.exe"" --daemon"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#AppExe}"; Parameters: "--daemon"; Description: "Launch {#AppName}"; Flags: postinstall nowait runasoriginaluser

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/IM entropy.exe /F"; RunOnceId: "StopEntropy"; Flags: runhidden

[Code]
// Per-user state written by the app (crates/entropy-app/src/platform.rs):
// the Explorer context menu, and the autostart Run / StartupApproved values.
// Settings and history under %APPDATA%\entropy are deliberately kept.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\*\shell\Entropy');
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Directory\shell\Entropy');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Entropy');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run', 'Entropy');
  end;
end;
