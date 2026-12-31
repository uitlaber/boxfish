; The Windows installer of Boxfish. Built by scripts\windows-installer.ps1,
; which passes the version, the program and the folder of the result.

#ifndef Version
  #error Pass /DVersion=..., see scripts\windows-installer.ps1
#endif
#ifndef Exe
  #error Pass /DExe=..., see scripts\windows-installer.ps1
#endif
; The licences go with every copy of the program.
#ifnexist "..\LICENSE"
  #error LICENSE is missing
#endif
#ifnexist "..\THIRD-PARTY-LICENSES.txt"
  #error THIRD-PARTY-LICENSES.txt is missing: cargo run -p licenses
#endif

; A test build (/DTestBuild) stands apart from the real one in everything, so
; that it can be tried on a computer where Boxfish is in use. Its program
; should be built with the same identity of the notifications, "Boxfish Test".
#ifdef TestBuild
  #define Name "Boxfish Test"
  #define Id "{{86DB7AA3-B367-4C9B-A0D7-D91190BB7DF1}"
  #define OutputName "Boxfish-Test-Setup-" + Version
  ; As `ID` in crates/app/src/notifications.rs.
  #define Aumid "Boxfish Test"
#else
  #define Name "Boxfish"
  ; Never change it: a new version finds the old one by it.
  #define Id "{{5B9CA0DD-2AF3-4E6C-800C-EF293D5771AC}"
  #define OutputName "Boxfish-Setup-" + Version
  #define Aumid "Boxfish"
#endif

[Setup]
AppId={#Id}
AppName={#Name}
AppVersion={#Version}
AppVerName={#Name} {#Version}
AppPublisher=uitlaber
AppPublisherURL=https://github.com/uitlaber/boxfish
VersionInfoVersion={#Version}
VersionInfoProductName={#Name}

; For the person who installs it alone, with no rights of an administrator.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\{#Name}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1703: GPUI's text system (DirectWriteTextSystem::new in
; gpui-fast-windows) does not start on anything older, and boxfish.exe imports
; icuuc.dll, which came with the same version.
MinVersion=10.0.15063

WizardStyle=modern
SetupIconFile=..\crates\app\assets\logo\boxfish.ico
UninstallDisplayIcon={app}\boxfish.exe
UninstallDisplayName={#Name}
OutputBaseFilename={#OutputName}
Compression=lzma2/max
SolidCompression=yes

; The language of the system, with no question about it.
ShowLanguageDialog=no
UsePreviousLanguage=no

; Restart Manager is of no use here: the close button only hides the window of
; Boxfish, and the relays of agents have no window to ask. It would end them or
; give up. [Code] below looks for them and asks the person instead.
CloseApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[Messages]
english.ConfirmUninstall=Remove %1?%n%nYour hosts, settings, keys and saved passwords stay on this computer.
russian.ConfirmUninstall=Удалить %1?%n%nХосты, настройки, ключи и сохранённые пароли останутся на этом компьютере.
english.UninstalledAll=%1 was removed. Your hosts, settings, keys and saved passwords stay on this computer: the folder %APPDATA%\Boxfish and the Windows Credential Manager.
russian.UninstalledAll=Программа %1 удалена. Хосты, настройки, ключи и сохранённые пароли остались на этом компьютере: в папке %APPDATA%\Boxfish и в диспетчере учётных данных Windows.

[CustomMessages]
english.RunningTitle=Boxfish is running
russian.RunningTitle=Boxfish запущен
english.RunningText=Its window may be hidden by the clock. Choose “Quit Boxfish” in the menu of the icon, then click “Check again”.%n%nIf you force it to close, open terminals and tunnels break off and unsaved files are lost.
russian.RunningText=Окно может быть спрятано у часов. Выбери «Завершить Boxfish» в меню значка, потом нажми «Проверить ещё раз».%n%nЕсли закрыть принудительно, открытые терминалы и туннели оборвутся, а несохранённые файлы пропадут.
english.RunningAlsoRelays=Agents are connected too (boxfish.exe mcp): %1. Close those agents before checking again, or they keep the program busy.
russian.RunningAlsoRelays=Ещё подключены агенты (boxfish.exe mcp): %1. Закрой их перед проверкой, иначе программа останется занятой.
english.RelaysTitle=Agents are using Boxfish
russian.RelaysTitle=Boxfish занят агентами
english.RelaysText=Connections of agents are running (boxfish.exe mcp): %1. Close those agents, then click “Check again”.%n%nIf you force the connections to close, the agents lose Boxfish until they are started again.
russian.RelaysText=Работают подключения агентов (boxfish.exe mcp): %1. Закрой этих агентов, потом нажми «Проверить ещё раз».%n%nЕсли закрыть подключения принудительно, агенты потеряют Boxfish до своего перезапуска.
english.CheckAgain=Check again
russian.CheckAgain=Проверить ещё раз
english.ForceClose=Force close and continue
russian.ForceClose=Закрыть принудительно и продолжить
english.Busy=The program file is in use: %1%n%nClose Boxfish and everything that started it, then try again.
russian.Busy=Файл программы занят: %1%n%nЗакрой Boxfish и всё, что его запустило, и повтори.
english.NothingChanged=Boxfish is still running, nothing was changed. Quit it and run this again.
russian.NothingChanged=Boxfish всё ещё запущен, ничего не изменено. Заверши его и запусти ещё раз.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; `boxfish.exe mcp` is the relay of the agents, so boxfish-mcp.exe is not needed.
Source: "{#Exe}"; DestDir: "{app}"; DestName: "boxfish.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; The same AppUserModelId as the program gives itself: the notifications and the
; taskbar then go with these shortcuts.
Name: "{autoprograms}\{#Name}"; Filename: "{app}\boxfish.exe"; WorkingDir: "{app}"; AppUserModelID: "{#Aumid}"
Name: "{autodesktop}\{#Name}"; Filename: "{app}\boxfish.exe"; WorkingDir: "{app}"; AppUserModelID: "{#Aumid}"; Tasks: desktopicon

[Registry]
; The program writes this key itself, for the name and the picture of its
; notifications. It is only removed here.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\{#Aumid}"; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\boxfish.exe"; Description: "{cm:LaunchProgram,{#Name}}"; Flags: nowait postinstall skipifsilent

[Code]
// The processes of the installed program, and of no other boxfish.exe.
function Processes: Variant;
var
  Locator, Service: Variant;
begin
  Locator := CreateOleObject('WbemScripting.SWbemLocator');
  Service := Locator.ConnectServer('.', 'root\CIMV2');
  Result := Service.ExecQuery(
    'SELECT ProcessId, ExecutablePath, CommandLine FROM Win32_Process WHERE Name = ''boxfish.exe''');
end;

function IsOurs(Process: Variant): Boolean;
var
  Path: String;
begin
  Result := False;
  // Null for a process that may not be looked into.
  if VarIsNull(Process.ExecutablePath) then
    exit;
  Path := Process.ExecutablePath;
  Result := CompareText(Path, ExpandConstant('{app}\boxfish.exe')) = 0;
end;

// `boxfish.exe mcp`, the relay an agent starts.
function IsRelay(Process: Variant): Boolean;
var
  Line: String;
begin
  Result := False;
  if VarIsNull(Process.CommandLine) then
    exit;
  Line := Process.CommandLine;
  Line := Lowercase(Trim(Line)) + ' ';
  Result := Pos(' mcp ', Line) > 0;
end;

procedure CountRunning(var Windows, Relays: Integer);
var
  List, Process: Variant;
  I: Integer;
begin
  Windows := 0;
  Relays := 0;
  try
    List := Processes;
    for I := 0 to List.Count - 1 do
    begin
      Process := List.ItemIndex(I);
      if IsOurs(Process) then
      begin
        if IsRelay(Process) then
          Relays := Relays + 1
        else
          Windows := Windows + 1;
      end;
    end;
  except
    // The file itself is looked at too, see `Busy`.
    Log('The list of processes: ' + GetExceptionMessage);
  end;
end;

procedure EndRunning;
var
  List, Process: Variant;
  I: Integer;
begin
  try
    List := Processes;
    for I := 0 to List.Count - 1 do
    begin
      Process := List.ItemIndex(I);
      if IsOurs(Process) then
      try
        Process.Terminate();
      except
        // Gone by itself meanwhile.
        Log('Ending a process: ' + GetExceptionMessage);
      end;
    end;
  except
    Log('The list of processes: ' + GetExceptionMessage);
  end;
end;

// Whether the program file is held by someone: a running one cannot be opened
// for writing.
function Busy: Boolean;
var
  Path: String;
  Stream: TFileStream;
begin
  Result := False;
  Path := ExpandConstant('{app}\boxfish.exe');
  if not FileExists(Path) then
    exit;
  try
    Stream := TFileStream.Create(Path, fmOpenReadWrite or fmShareExclusive);
    Stream.Free;
  except
    Result := True;
  end;
end;

// Waits until the program may be replaced or removed, asking the person what to
// do while it runs. Nothing is ended without their word, and nothing at all
// when there is nobody to ask. False: leave everything as it is.
function MakeWay(Silent: Boolean): Boolean;
var
  Windows, Relays, Answer, Wait: Integer;
  Title, Text: String;
begin
  while True do
  begin
    CountRunning(Windows, Relays);
    if (Windows + Relays = 0) and not Busy then
    begin
      Result := True;
      exit;
    end;
    Log(Format('Boxfish is running: %d windows, %d relays', [Windows, Relays]));
    if Silent then
      break;

    if Windows + Relays = 0 then
    begin
      if SuppressibleMsgBox(FmtMessage(CustomMessage('Busy'), [ExpandConstant('{app}\boxfish.exe')]),
        mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
        break;
      continue;
    end;

    if Windows > 0 then
    begin
      Title := CustomMessage('RunningTitle');
      Text := CustomMessage('RunningText');
      if Relays > 0 then
        Text := Text + #13#10#13#10 +
          FmtMessage(CustomMessage('RunningAlsoRelays'), [IntToStr(Relays)]);
    end
    else
    begin
      Title := CustomMessage('RelaysTitle');
      Text := FmtMessage(CustomMessage('RelaysText'), [IntToStr(Relays)]);
    end;
    // A line may not start with a bracket: it would be read as a section.
    Answer := SuppressibleTaskDialogMsgBox(Title, Text, mbError,
      MB_YESNOCANCEL, [CustomMessage('CheckAgain'), CustomMessage('ForceClose')],
      0, IDCANCEL);

    if Answer = IDNO then
    begin
      EndRunning;
      // A process takes a moment to let go of its file.
      for Wait := 1 to 50 do
      begin
        CountRunning(Windows, Relays);
        if (Windows + Relays = 0) and not Busy then
          break;
        Sleep(100);
      end;
    end
    else if Answer <> IDYES then
      break;
  end;
  Result := False;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not MakeWay(WizardSilent) then
    Result := CustomMessage('NothingChanged');
end;

function InitializeUninstall: Boolean;
begin
  Result := MakeWay(UninstallSilent);
end;
