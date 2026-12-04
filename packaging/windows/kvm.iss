; Setup .exe for kvm-server or kvm-client (Inno Setup 6), built by the release
; workflow:
;   iscc /DBin=kvm-server "/DTitle=KVM Server" /DVersion=0.1.0 /DAppId=<guid>
;        /DExe=target\release\kvm-server.exe /Odist /Fkvm-server-setup kvm.iss
; Installs to Program Files\<Bin>, adds a Start menu shortcut and lets the
; program through Windows Firewall from the local subnet only.

[Setup]
AppId={{{#AppId}}
AppName={#Title}
AppVersion={#Version}
AppPublisher=kvm
AppPublisherURL=https://github.com/quinnjr/kvm
DefaultDirName={autopf}\{#Bin}
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\{#Bin}.exe
SetupIconFile=kvm-common\assets\kvm.ico
SourceDir=..\..
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#Exe}"; DestDir: "{app}"; DestName: "{#Bin}.exe"; Flags: ignoreversion
Source: "LICENSE-MIT"; DestDir: "{app}"
Source: "LICENSE-APACHE"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\{#Title}"; Filename: "{app}\{#Bin}.exe"

[Registry]
; "Start when I sign in" (set from the app) shouldn't outlive the program.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "{#Bin}"; Flags: uninsdeletevalue dontcreatekey

[Run]
; Replace any rule an earlier install added, then allow the LAN only.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#Bin}"""; Flags: runhidden
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#Bin}"" dir=in action=allow program=""{app}\{#Bin}.exe"" remoteip=localsubnet"; Flags: runhidden
Filename: "{app}\{#Bin}.exe"; Description: "Start {#Title}"; Flags: postinstall nowait skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#Bin}"""; Flags: runhidden; RunOnceId: "firewall"
