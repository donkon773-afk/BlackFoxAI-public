# BlackFox AI Workstation — запуск хаба кластера.
# Сервер стартует отдельным процессом (переживает закрытие этого окна),
# лог пишется в data\hub.log, интерфейс открывается по нужной схеме (https/http).
$ErrorActionPreference = "Stop"
$Dir  = Split-Path -Parent $MyInvocation.MyCommand.Definition
$Port = 8765
$Log  = Join-Path $Dir "data\hub.log"

$py = @(
  "$env:LOCALAPPDATA\Programs\Python\Python312\python.exe",
  (Get-Command python.exe -ErrorAction SilentlyContinue).Source
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $py) { Write-Host "Python не найден." -ForegroundColor Red; exit 1 }

$alive = $false
try { $alive = [bool](Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) }
catch { $alive = [bool]((netstat -ano) -match ":$Port\s.*LISTENING") }

if ($alive) {
  Write-Host "[*] Хаб уже работает на порту $Port (возможно, из другой папки — например, боевой, а не из распакованного архива)."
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
    $c0 = Get-Content (Join-Path $Dir "data\config.json") -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($c0.settings.security.bind -eq "tailscale") {
      $bw = $c0.settings.security.network.bind_wait_s
      $waitS = $(if ($bw -is [int] -and $bw -ge 0 -and $bw -le 600) { $bw } else { 120 }) + 15; $tsWait = $true
    }
  } catch {}
  # хаб из этой папки уже запущен и ждёт Tailscale (порт ещё закрыт) — второй процесс не нужен, ждём первый
  $hubPath = Join-Path $Dir "hub_server.py"
  $running = $null
  try { $running = Get-CimInstance Win32_Process -Filter "Name like 'python%'" -ErrorAction SilentlyContinue |
          Where-Object { $_.CommandLine -and $_.CommandLine.Contains($hubPath) -and $_.CommandLine -match "\s$Port(\s|$)" } | Select-Object -First 1 } catch {}
  if ($running) {
    Write-Host "[1/2] Хаб из этой папки уже запускается (PID $($running.ProcessId)) — жду, пока он откроет порт..."
  } else {
    Write-Host "[1/2] Запуск сервера кластера..."
    $si = ([wmiclass]"Win32_ProcessStartup").CreateInstance(); $si.ShowWindow = 0
    $cmd = "cmd.exe /c `"`"$py`" -u `"$Dir\hub_server.py`" $Port >> `"$Log`" 2>&1`""
    $r = ([wmiclass]"Win32_Process").Create($cmd, $Dir, $si)
    if ($r.ReturnValue -ne 0) { Write-Host "Не удалось запустить (код $($r.ReturnValue))." -ForegroundColor Red; exit 1 }
  }
  $t0 = Get-Date; $said = 0
  while (((Get-Date) - $t0).TotalSeconds -lt $waitS) {
    Start-Sleep -Milliseconds 400
    try { if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) { $alive = $true; break } } catch {}
    $el = [int]((Get-Date) - $t0).TotalSeconds
    if ($tsWait -and $el -ge 12 -and $el - $said -ge 15) {
      $said = $el; Write-Host "    ...хаб ждёт адрес Tailscale (bind=tailscale), прошло $el из $waitS с"
    }
  }
  if (-not $alive) {
    Write-Host "Сервер не поднялся. Последние строки лога:" -ForegroundColor Red
    if (Test-Path $Log) { Get-Content $Log -Tail 25 }
    exit 1
  }
}

# Адрес берётся из настроек: сертификат выписан на имя хаба, поэтому открывать
# нужно именно по нему — по 127.0.0.1 браузер пожалуется на несовпадение имени.
$scheme = "http"; $host_ = "127.0.0.1"
try {
  $cfg = Get-Content (Join-Path $Dir "data\config.json") -Raw -Encoding UTF8 | ConvertFrom-Json
  if ($cfg.settings.security.tls.enabled) { $scheme = "https" }
  $tunnel = $cfg.settings.connection.tunnel_host
  if ($scheme -eq "https" -and $tunnel) { $host_ = $tunnel }
} catch {}

$url = "${scheme}://${host_}:$Port"
Write-Host "[2/2] Интерфейс: $url"
$ff = "C:\Program Files\Mozilla Firefox\firefox.exe"
if (Test-Path $ff) { Start-Process $ff -ArgumentList "-new-window", $url } else { Start-Process $url }
