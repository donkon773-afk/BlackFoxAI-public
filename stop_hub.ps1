# BlackFox AI Workstation - stop the production hub on port 8765.
# Own actions are logged to data\hub_control.log (the server keeps data\hub.log open).
$ErrorActionPreference = "SilentlyContinue"
$Dir  = Split-Path -Parent $MyInvocation.MyCommand.Definition
$Port = 8765
$Log  = Join-Path $Dir "data\hub_control.log"
$ts   = Get-Date -Format "yyyy-MM-dd HH:mm:ss"

function Note($m) { try { Add-Content -Path $Log -Value "[$ts] $m" -ErrorAction SilentlyContinue } catch {} }

$ids = @()
try { $ids = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique } catch {}
if (-not $ids) {
  $ids = Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object { $_.CommandLine -match 'hub_server\.py' } | Select-Object -ExpandProperty ProcessId
}
if (-not $ids) {
  Write-Host "Hub is not running (port $Port is free)."
  Note "stop_hub: hub was not running"
  return
}
foreach ($procId in $ids) {
  try {
    Stop-Process -Id $procId -Force -ErrorAction Stop
    Write-Host "Stopped hub process PID $procId"
    Note "stop_hub: killed PID $procId"
  } catch {
    Write-Host "Could not stop PID $procId"
  }
}
Write-Host "Hub stopped."
