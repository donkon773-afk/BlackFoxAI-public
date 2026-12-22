# BlackFox AI Workstation — запуск Rust-хаба (bf-hub.exe), замена launch_hub.ps1 Python-хаба.
# Сервер стартует отдельным процессом (переживает закрытие этого окна), вывод пишется в <данные>\hub.log
# («Журнал хаба» в интерфейсе, код первичной настройки BFS-…), интерфейс открывается по нужной схеме (https/http).
# Пути и порт — rust_hub_common.ps1 (по умолчанию: bf-hub.exe рядом, данные и корень — папки Python-хаба, порт 8765).
#   -Env @{ИМЯ="значение"} — дополнительные переменные окружения хаба (проверка на временных данных и т. п.).
[CmdletBinding()]
param([switch]$NoBrowser, [int]$Port = 8765, [string]$HubExe = "", [string]$Base = "", [string]$Data = "",
      [hashtable]$Env = @{})
$ErrorActionPreference = "Stop"
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Definition
. (Join-Path $Dir "rust_hub_common.ps1")
$P = Resolve-BfHubPaths -ScriptDir $Dir -HubExe $HubExe -Base $Base -Data $Data
$Log = $P.Log
if (-not (Test-Path $P.Exe)) { Write-Host "bf-hub.exe не найден: $($P.Exe)" -ForegroundColor Red; exit 1 }

$alive = Test-BfHubPort $Port

if ($alive) {
  if ($NoBrowser) { Write-Host "Hub is already listening on $Port."; exit 0 }
  Write-Host "[*] Хаб уже работает на порту $Port (возможно, другой: Python-хаб или хаб из другой папки)."
  # Спросим у работающего хаба, где его интерфейс: на простой http он отвечает
  # редиректом на свой https-адрес (или 200, если TLS выключен).
  try {
    $req = [System.Net.HttpWebRequest]::Create("http://127.0.0.1:$Port/")
    $req.AllowAutoRedirect = $false; $req.Timeout = 5000
    try { $resp = $req.GetResponse() } catch [System.Net.WebException] { $resp = $_.Exception.Response }
    if ($resp) {
      $loc = $resp.Headers["Location"]
      if ($loc) { Write-Host "[2/2] Интерфейс: $loc"; Start-Process $loc; exit 0 }
      if ([int]$resp.StatusCode -eq 200) { Write-Host "[2/2] Интерфейс: http://127.0.0.1:$Port"; Start-Process "http://127.0.0.1:$Port"; exit 0 }
    }
  } catch {}
} else {
  # bind=tailscale (Bastion Э1, fail-closed): после перезагрузки ПК хаб ждёт адрес Tailscale до security.network.bind_wait_s
  # (120 с) и только потом открывает порт — ждём столько же с запасом, а не 12 с
  $waitS = 12; $tsWait = $false
  try {
    $c0 = Get-Content (Join-Path $P.Data "config.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($c0.settings.security.bind -eq "tailscale") {
      $bw = $c0.settings.security.network.bind_wait_s
      $waitS = $(if ($bw -is [int] -and $bw -ge 0 -and $bw -le 600) { $bw } else { 120 }) + 15; $tsWait = $true
    }
  } catch {}
  # этот bf-hub.exe на этом порту уже запущен и ждёт Tailscale (порт ещё закрыт) — второй процесс не нужен, ждём первый
  $running = Get-BfHubProcess -P $P -Port $Port | Select-Object -First 1
  if ($running) {
    Write-Host "[1/2] Хаб уже запускается (PID $($running.ProcessId)) — жду, пока он откроет порт..."
  } else {
    Write-Host "[1/2] Запуск сервера кластера (Rust, $($P.Exe))..."
    $rc = Start-BfHub -P $P -Port $Port -Env $Env
    if ($rc -ne 0) { Write-Host "Не удалось запустить (код $rc)." -ForegroundColor Red; exit 1 }
  }
  $t0 = Get-Date; $said = 0
  while (((Get-Date) - $t0).TotalSeconds -lt $waitS) {
    Start-Sleep -Milliseconds 400
    if (Test-BfHubPort $Port) { $alive = $true; break }
    $el = [int]((Get-Date) - $t0).TotalSeconds
    if ($tsWait -and $el -ge 12 -and $el - $said -ge 15) {
      $said = $el; Write-Host "    ...хаб ждёт адрес Tailscale (bind=tailscale), прошло $el из $waitS с"
    }
  }
  if (-not $alive) {
    Write-Host "Сервер не поднялся. Последние строки лога:" -ForegroundColor Red
    if (Test-Path $Log) { Get-Content $Log -Tail 25 -Encoding UTF8 }
    exit 1
  }
}

if ($NoBrowser) { Write-Host "Hub is listening on $Port."; exit 0 }

# Адрес берётся из настроек: сертификат выписан на имя хаба, поэтому открывать
# нужно именно по нему — по 127.0.0.1 браузер пожалуется на несовпадение имени.
$scheme = "http"; $host_ = "127.0.0.1"
try {
  $cfg = Get-Content (Join-Path $P.Data "config.json") -Raw -Encoding UTF8 | ConvertFrom-Json
  if ($cfg.settings.security.tls.enabled) { $scheme = "https" }
  $tunnel = $cfg.settings.connection.tunnel_host
  if ($scheme -eq "https" -and $tunnel) { $host_ = $tunnel }
} catch {}

$url = "${scheme}://${host_}:$Port"
Write-Host "[2/2] Интерфейс: $url"
$ff = "C:\Program Files\Mozilla Firefox\firefox.exe"
if (Test-Path $ff) { Start-Process $ff -ArgumentList "-new-window", $url } else { Start-Process $url }
