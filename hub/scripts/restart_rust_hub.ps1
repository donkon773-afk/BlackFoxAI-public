# BlackFox AI Workstation - restart the production Rust hub (bf-hub.exe) on port 8765; replaces restart_hub.ps1.
# Own actions are logged to <data>\hub_control.log; server stdout/stderr go to <data>\hub.log.
# The hub's own "restart_hub" tool (hub_dev) runs this script when it lies next to bf-hub.exe.
param([switch]$CheckLocalLegion, [int]$Port = 8765, [string]$HubExe = "", [string]$Base = "", [string]$Data = "",
      [hashtable]$Env = @{})
$ErrorActionPreference = "Continue"
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Definition
. (Join-Path $Dir "rust_hub_common.ps1")
$P = Resolve-BfHubPaths -ScriptDir $Dir -HubExe $HubExe -Base $Base -Data $Data
$Log  = $P.Log
$Ctrl = Join-Path $P.Data "hub_control.log"
function Write-BfNote($m) { try { Add-Content -Path $Ctrl -Value ("[" + (Get-Date -Format "yyyy-MM-dd HH:mm:ss") + "] " + $m) -Encoding UTF8 -ErrorAction SilentlyContinue } catch {} }
Write-BfNote "restart_rust_hub: requested"
if (-not (Test-Path $P.Exe)) { Write-Host "bf-hub.exe not found: $($P.Exe)" -ForegroundColor Red; Write-BfNote "restart_rust_hub: bf-hub.exe not found"; exit 1 }

# 1) stop any running hub on this port (releases the hub.log handle too)
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Dir "stop_rust_hub.ps1") `
  -Port $Port -HubExe $P.Exe -Base $P.Base -Data $P.Data

# wait for the port to free up
for ($i = 0; $i -lt 20; $i++) {
  if (-not (Test-BfHubPort $Port)) { break }
  Start-Sleep -Milliseconds 300
}

# 2) start the server again, detached, same way launch_rust_hub.ps1 does (hub.log > 20 MB goes to hub.log.1 first)
$extra = if ($CheckLocalLegion) { " --check-local-legion" } else { "" }
$rc = Start-BfHub -P $P -Port $Port -Extra $extra -Env $Env
if ($rc -ne 0) { Write-Host "Failed to start (code $rc)." -ForegroundColor Red; Write-BfNote "restart_rust_hub: start failed code $rc"; exit 1 }

$alive = $false
for ($i = 0; $i -lt 30; $i++) {
  Start-Sleep -Milliseconds 400
  if (Test-BfHubPort $Port) { $alive = $true; break }
}
if ($alive) {
  Write-Host "Hub restarted on port $Port."
  Write-BfNote "restart_rust_hub: hub is up on port $Port"
} else {
  Write-Host "Hub did not come up. Last log lines:" -ForegroundColor Red
  if (Test-Path $Log) { Get-Content $Log -Tail 25 -Encoding UTF8 }
  Write-BfNote "restart_rust_hub: FAILED to start"
  exit 1
}
