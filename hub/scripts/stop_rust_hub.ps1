# BlackFox AI Workstation — остановка хаба на порту 8765 (Rust-хаб; замена stop_hub.ps1 Python-хаба).
# Свои действия пишет в <данные>\hub_control.log (сервер держит hub.log открытым).
# Сначала штатно: файл <данные>\hub.stop.<порт> — хаб ждёт идущие ответы до 20 с, отменяет остальные, сохраняет чаты
# и выходит (так же останавливается и Python-хаб с теми же данными). Не вышел за -GraceSec секунд — завершается силой.
param([int]$Port = 8765, [string]$HubExe = "", [string]$Base = "", [string]$Data = "", [int]$GraceSec = 40)
$ErrorActionPreference = "SilentlyContinue"
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Definition
. (Join-Path $Dir "rust_hub_common.ps1")
$P = Resolve-BfHubPaths -ScriptDir $Dir -HubExe $HubExe -Base $Base -Data $Data
$Log = Join-Path $P.Data "hub_control.log"
$ts  = Get-Date -Format "yyyy-MM-dd HH:mm:ss"

function Write-BfNote($m) { try { Add-Content -Path $Log -Value "[$ts] $m" -Encoding UTF8 -ErrorAction SilentlyContinue } catch {} }

$ids = @()
try { $ids = @(Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique) } catch {}
if (-not $ids) {
  # порт ещё закрыт (bind=tailscale ждёт адрес) — этот bf-hub.exe с этим портом в командной строке
  $ids = @(Get-BfHubProcess -P $P -Port $Port | Select-Object -ExpandProperty ProcessId)
}
if (-not $ids) {
  Write-Host "Hub is not running (port $Port is free)."
  Write-BfNote "stop_rust_hub: hub was not running"
  return
}
$Flag = Join-Path $P.Data "hub.stop.$Port"
try { Set-Content -Path $Flag -Value $ts -Encoding ASCII -ErrorAction Stop; Write-BfNote "stop_rust_hub: graceful stop requested ($Flag)" } catch { Write-BfNote "stop_rust_hub: could not write stop flag" }
$deadline = (Get-Date).AddSeconds($GraceSec)
while ((Get-Date) -lt $deadline) {
  $left = @($ids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
  if ($left.Count -eq 0) { break }
  Start-Sleep -Milliseconds 500
}
foreach ($procId in $ids) {
  if (-not (Get-Process -Id $procId -ErrorAction SilentlyContinue)) {
    Write-Host "Hub process PID $procId exited gracefully"
    Write-BfNote "stop_rust_hub: PID $procId exited gracefully"
    continue
  }
  try {
    Stop-Process -Id $procId -Force -ErrorAction Stop
    Write-Host "Hub PID $procId did not exit in $GraceSec s - killed"
    Write-BfNote "stop_rust_hub: PID $procId did not exit in $GraceSec s, killed"
  } catch {
    Write-Host "Could not stop PID $procId"
  }
}
Remove-Item -Path $Flag -ErrorAction SilentlyContinue
Write-Host "Hub stopped."
