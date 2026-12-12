; Instalador de Van.Live para Windows (Inno Setup 6).
; Se genera con scripts\build-installer.ps1, que compila la versión release y
; pasa la versión de Cargo.toml en /DAppVersion.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define AppName "Van.Live Studio"
#define AppExe "Van.Live Studio.exe"
#define Root ".."

[Setup]
; Identificador fijo del producto: no cambiarlo (lo usan las actualizaciones y la desinstalación).
AppId={{1CB9AD31-9736-4636-AFC9-5CACD92153D1}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Van.Live Studio
AppComments=Based on Midulive by midudev (https://github.com/midudev/midulive)
AppCopyright=Copyright (C) 2026 Miguel Ángel Durán (midudev)
VersionInfoDescription=Instalador de {#AppName}
VersionInfoVersion={#AppVersion}
; Por usuario y sin pedir administrador; el asistente permite instalar para todos.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
SetupIconFile={#Root}\resources\windows\vanlive.ico
WizardStyle=modern
WizardSmallImageFile={#Root}\resources\windows\vanlive.png
LicenseFile={#Root}\LICENSE
InfoBeforeFile=LEEME.txt
OutputDir={#Root}\dist
OutputBaseFilename=Van.Live-Studio-Setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#Root}\target\release\vanlive.exe"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
Source: "{#Root}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\TRADEMARKS.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "LEEME.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; La configuración del usuario (%APPDATA%\Van.Live) no se borra al desinstalar:
; así no se pierden escenas ni claves de emisión al reinstalar.
