# BlackFox AI Workstation - restart the production hub on port 8765.
# Own actions are logged to data\hub_control.log; server stdout/stderr go to data\hub.log.
$ErrorActionPreference = "Continue"
$Dir  = Split-Path -Parent $MyInvocation.MyCommand.Definition
$Port = 8765
$Log  = Join-Path $Dir "data\hub.log"
$Ctrl = Join-Path $Dir "data\hub_control.log"
function Note($m) { try { Add-Content -Path $Ctrl -Value ("[" + (Get-Date -Format "yyyy-MM-dd HH:mm:ss") + "] " + $m) -ErrorAction SilentlyContinue } catch {} }
Note "restart_hub: requested"

# 1) stop any running hub on this port (releases the hub.log handle too)
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Dir "stop_hub.ps1")

# wait for the port to free up
for ($i = 0; $i -lt 20; $i++) {
  $alive = $false
  try { $alive = [bool](Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) } catch {}
  if (-not $alive) { break }
  Start-Sleep -Milliseconds 300
}

# 2) start the server again, detached, same way launch_hub.ps1 does
$py = @(
  "$env:LOCALAPPDATA\Programs\Python\Python312\python.exe",
  (Get-Command python.exe -ErrorAction SilentlyContinue).Source
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $py) { Write-Host "Python not found." -ForegroundColor Red; Note "restart_hub: python not found"; exit 1 }

$si = ([wmiclass]"Win32_ProcessStartup").CreateInstance(); $si.ShowWindow = 0
$cmd = "cmd.exe /c `"`"$py`" -u `"$Dir\hub_server.py`" $Port >> `"$Log`" 2>&1`""
$r = ([wmiclass]"Win32_Process").Create($cmd, $Dir, $si)
if ($r.ReturnValue -ne 0) { Write-Host "Failed to start (code $($r.ReturnValue))." -ForegroundColor Red; Note "restart_hub: start failed code $($r.ReturnValue)"; exit 1 }

$alive = $false
for ($i = 0; $i -lt 30; $i++) {
  Start-Sleep -Milliseconds 400
  try { if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) { $alive = $true; break } } catch {}
}
if ($alive) {
  Write-Host "Hub restarted on port $Port."
  Note "restart_hub: hub is up on port $Port"
} else {
  Write-Host "Hub did not come up. Last log lines:" -ForegroundColor Red
  if (Test-Path $Log) { Get-Content $Log -Tail 25 }
  Note "restart_hub: FAILED to start"
  exit 1
}
