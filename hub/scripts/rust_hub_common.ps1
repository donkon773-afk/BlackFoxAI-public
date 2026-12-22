# BlackFox AI Workstation — общие настройки и помощники сценариев Rust-хаба.
# Подключается из launch_rust_hub.ps1, restart_rust_hub.ps1, stop_rust_hub.ps1, autostart_rust_hub.ps1 (dot-source).
#
# Что откуда берётся (первое заданное):
#   bf-hub.exe  — параметр -HubExe; bf-hub.exe рядом со сценариями.
#   корень хаба — параметр -Base; переменная BLACKFOX_BASE; папка сценариев, если в ней hub_server.py;
#                 иначе $RustHubDefaultBase ниже (папка сценариев).
#   данные      — параметр -Data; переменная BLACKFOX_DATA; <корень>\data.
#   порт        — параметр -Port, по умолчанию 8765; задача планировщика — как у Python-хаба.
# Хаб получает BLACKFOX_BASE и BLACKFOX_DATA явно (через set в cmd.exe): процесс, запущенный через WMI или
# планировщиком, не наследует окружение этого окна.

$RustHubDefaultBase = $PSScriptRoot
$RustHubDefaultPort = 8765
$RustHubTaskName    = "BlackFox AI Workstation Hub"
# hub.log больше этого при запуске уходит в hub.log.1 (как R17 у Python-хаба)
$RustHubLogRotateBytes = 20MB

function Resolve-BfHubPaths {
  param([string]$ScriptDir, [string]$HubExe, [string]$Base, [string]$Data)
  if (-not $HubExe) { $HubExe = Join-Path $ScriptDir "bf-hub.exe" }
  if (-not $Base) { $Base = $env:BLACKFOX_BASE }
  if (-not $Base -and (Test-Path (Join-Path $ScriptDir "hub_server.py"))) { $Base = $ScriptDir }
  if (-not $Base) { $Base = $RustHubDefaultBase }
  if (-not $Data) { $Data = $env:BLACKFOX_DATA }
  if (-not $Data) { $Data = Join-Path $Base "data" }
  foreach ($p in @($HubExe, $Base, $Data)) {
    if ($p -match '["%]') { throw "Путь с символом "" или % не поддерживается: $p" }
  }
  [pscustomobject]@{
    Exe  = [System.IO.Path]::GetFullPath($HubExe)
    Base = [System.IO.Path]::GetFullPath($Base)
    Data = [System.IO.Path]::GetFullPath($Data)
    Log  = [System.IO.Path]::GetFullPath((Join-Path $Data "hub.log"))
  }
}

# Командная строка cmd.exe: переменные хаба, перенос большого hub.log в hub.log.1 (файл свободен только до
# запуска), запуск bf-hub.exe с выводом в hub.log — как у Python-хаба (`python -u hub_server.py >> hub.log 2>&1`).
# Возвращает аргументы cmd.exe после /c; целиком — "cmd.exe /c <это>".
function New-BfHubCmdArgs {
  param($P, [int]$Port, [string]$Extra = "", [hashtable]$Env = @{})
  $sets = @("set `"BLACKFOX_BASE=$($P.Base)`"", "set `"BLACKFOX_DATA=$($P.Data)`"")
  foreach ($k in ($Env.Keys | Sort-Object)) {
    $v = [string]$Env[$k]
    if ($k -notmatch '^[A-Za-z_][A-Za-z0-9_]*$' -or $v -match '["%]') { throw "Переменная окружения не поддерживается: $k" }
    $sets += "set `"$k=$v`""
  }
  $log = $P.Log
  $rotate = "(if exist `"$log`" for %I in (`"$log`") do if %~zI GTR $RustHubLogRotateBytes move /y `"$log`" `"$log.1`" >nul 2>&1)"
  $run = "`"$($P.Exe)`" $Port$Extra >> `"$log`" 2>&1"
  "`"" + (($sets -join " && ") + " && " + $rotate + " & " + $run) + "`""
}

function Test-BfHubPort {
  param([int]$Port)
  try { return [bool](Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) }
  catch { return [bool]((netstat -ano) -match ":$Port\s.*LISTENING") }
}

# Процессы bf-hub.exe этого EXE на этом порту (в том числе ещё не открывшие порт: bind=tailscale ждёт адрес).
function Get-BfHubProcess {
  param($P, [int]$Port)
  try {
    Get-CimInstance Win32_Process -Filter "Name = 'bf-hub.exe'" -ErrorAction SilentlyContinue |
      Where-Object { $_.ExecutablePath -and ([System.IO.Path]::GetFullPath($_.ExecutablePath) -eq $P.Exe) -and
                     $_.CommandLine -match "\s$Port(\s|$)" }
  } catch { @() }
}

# Запуск отдельным процессом (переживает закрытие окна и задание PowerShell), окно скрыто — как у Python-хаба.
function Start-BfHub {
  param($P, [int]$Port, [string]$Extra = "", [hashtable]$Env = @{})
  if (-not (Test-Path $P.Exe)) { throw "Нет bf-hub.exe: $($P.Exe)" }
  New-Item -ItemType Directory -Force -Path $P.Data | Out-Null
  $cmd = "cmd.exe /c " + (New-BfHubCmdArgs -P $P -Port $Port -Extra $Extra -Env $Env)
  $si = ([wmiclass]"Win32_ProcessStartup").CreateInstance(); $si.ShowWindow = 0
  $r = ([wmiclass]"Win32_Process").Create($cmd, $P.Base, $si)
  return $r.ReturnValue
}
