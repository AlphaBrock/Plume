#ifndef AppExePath
  #define AppExePath "..\..\target\release\Plume.exe"
#endif

; 未由构建脚本通过 /DMyAppVersion=... 传入时，直接读取 Plume.exe 内嵌的 ProductVersion（源自 Cargo.toml），无需手动维护版本号
#ifndef MyAppVersion
  #define MyAppVersion GetStringFileInfo(AppExePath, "ProductVersion")
#endif

#ifndef NoticesPath
  #define NoticesPath "..\..\THIRD_PARTY_NOTICES.txt"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

#ifndef OutputBaseName
  #define OutputBaseName "Plume-Setup-" + MyAppVersion + "-x64"
#endif

#ifndef SetupIconPath
  #define SetupIconPath "..\Plume.ico"
#endif

#ifndef AppArchitectures
  #define AppArchitectures "x64compatible"
#endif

#define MyAppName "Plume"
#define MyAppPublisher "Plume"
#define MyAppExeName "Plume.exe"
#define MyProgId "Plume.Markdown"

[Setup]
AppId={{7B6F1B52-3C8A-4E91-9D3A-5A9F2C81E6D4}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
ArchitecturesAllowed={#AppArchitectures}
ArchitecturesInstallIn64BitMode={#AppArchitectures}
DisableProgramGroupPage=yes
; 默认无需管理员即可安装到当前用户目录，也允许在安装向导中选择为所有用户安装
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ChangesAssociations=yes
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseName}
SetupIconFile={#SetupIconPath}
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
VersionInfoVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Setup
WizardImageStretch=no

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
chinesesimplified.GroupIntegration=文件关联与右键菜单：
chinesesimplified.TaskContextMenu=在 Markdown 文件右键菜单添加「使用 Plume 打开」
chinesesimplified.TaskAssociateMd=关联 .md / .markdown 文件使用 Plume 打开
chinesesimplified.OpenWithPlume=使用 Plume 打开
chinesesimplified.MarkdownDocDesc=Markdown 文档
chinesesimplified.AppDesc=Plume 所见即所得 Markdown 编辑器
chinesesimplified.ConfirmRemoveData=是否同时清除 Plume 的应用配置与缓存数据？%n%n注意：不会删除 Pictures\Plume 与 Videos\Plume 中的图片和视频文件。

english.GroupIntegration=File Associations & Context Menu:
english.TaskContextMenu=Add "Open with Plume" to Markdown file context menu
english.TaskAssociateMd=Associate .md / .markdown files with Plume
english.OpenWithPlume=Open with Plume
english.MarkdownDocDesc=Markdown Document
english.AppDesc=Plume WYSIWYG Markdown Editor
english.ConfirmRemoveData=Also remove Plume settings and cache data?%n%nNote: Your media files in Pictures\Plume and Videos\Plume will NOT be deleted.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "contextmenu"; Description: "{cm:TaskContextMenu}"; GroupDescription: "{cm:GroupIntegration}"
Name: "associate_md"; Description: "{cm:TaskAssociateMd}"; GroupDescription: "{cm:GroupIntegration}"

[Files]
Source: "{#AppExePath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#NoticesPath}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; App Paths：支持 Win+R 输入 Plume 启动
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#MyAppExeName}"; ValueType: string; ValueName: ""; ValueData: "{app}\{#MyAppExeName}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\{#MyAppExeName}"; ValueType: string; ValueName: "Path"; ValueData: "{app}"

; Applications\Plume.exe：让「打开方式」始终能正确显示 Plume 图标与名称
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#MyAppName}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\shell\open"; ValueType: string; ValueName: ""; ValueData: "{cm:OpenWithPlume}"
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\shell\open"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"",0"
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\SupportedTypes"; ValueType: string; ValueName: ".md"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\SupportedTypes"; ValueType: string; ValueName: ".markdown"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\SupportedTypes"; ValueType: string; ValueName: ".mdown"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#MyAppExeName}\SupportedTypes"; ValueType: string; ValueName: ".mkd"; ValueData: ""

; 右键菜单「使用 Plume 打开」（.md / .markdown / .mdown / .mkd）
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.md\shell\OpenWithPlume"; ValueType: string; ValueName: ""; ValueData: "{cm:OpenWithPlume}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.md\shell\OpenWithPlume"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.md\shell\OpenWithPlume\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.markdown\shell\OpenWithPlume"; ValueType: string; ValueName: ""; ValueData: "{cm:OpenWithPlume}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.markdown\shell\OpenWithPlume"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.markdown\shell\OpenWithPlume\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mdown\shell\OpenWithPlume"; ValueType: string; ValueName: ""; ValueData: "{cm:OpenWithPlume}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mdown\shell\OpenWithPlume"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mdown\shell\OpenWithPlume\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mkd\shell\OpenWithPlume"; ValueType: string; ValueName: ""; ValueData: "{cm:OpenWithPlume}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mkd\shell\OpenWithPlume"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.mkd\shell\OpenWithPlume\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: contextmenu

; .md / .markdown / .mdown / .mkd 文件关联与 Windows「默认应用」注册
Root: HKA; Subkey: "Software\Classes\{#MyProgId}"; ValueType: string; ValueName: ""; ValueData: "{cm:MarkdownDocDesc}"; Flags: uninsdeletekey; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\{#MyProgId}"; ValueType: string; ValueName: "FriendlyTypeName"; ValueData: "{cm:MarkdownDocDesc}"; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\{#MyProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\{#MyProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: associate_md

Root: HKA; Subkey: "Software\Classes\.md"; ValueType: string; ValueName: ""; ValueData: "{#MyProgId}"; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.md\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.markdown"; ValueType: string; ValueName: ""; ValueData: "{#MyProgId}"; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.markdown\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.mdown"; ValueType: string; ValueName: ""; ValueData: "{#MyProgId}"; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.mdown\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.mkd"; ValueType: string; ValueName: ""; ValueData: "{#MyProgId}"; Flags: uninsdeletevalue; Tasks: associate_md
Root: HKA; Subkey: "Software\Classes\.mkd\OpenWithProgids"; ValueType: string; ValueName: "{#MyProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate_md

Root: HKA; Subkey: "Software\Plume"; Flags: uninsdeletekeyifempty; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "{#MyAppName}"; Flags: uninsdeletekey; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "{cm:AppDesc}"; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities\FileAssociations"; ValueType: string; ValueName: ".md"; ValueData: "{#MyProgId}"; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities\FileAssociations"; ValueType: string; ValueName: ".markdown"; ValueData: "{#MyProgId}"; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mdown"; ValueData: "{#MyProgId}"; Tasks: associate_md
Root: HKA; Subkey: "Software\Plume\Capabilities\FileAssociations"; ValueType: string; ValueName: ".mkd"; ValueData: "{#MyProgId}"; Tasks: associate_md
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "{#MyAppName}"; ValueData: "Software\Plume\Capabilities"; Flags: uninsdeletevalue; Tasks: associate_md

[UninstallRun]
; 卸载前清理用户在软件内手动写入的 HKCU 右键菜单与文件关联，避免残留
Filename: "{app}\{#MyAppExeName}"; Parameters: "--unregister-integration"; Flags: runhidden waituntilterminated; RunOnceId: "PlumeUnregisterIntegration"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
  begin
    DataDir := ExpandConstant('{userappdata}\Plume');
    if DirExists(DataDir) then
    begin
      if MsgBox(CustomMessage('ConfirmRemoveData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DelTree(DataDir, True, True, True);
      end;
    end;
  end;
end;
