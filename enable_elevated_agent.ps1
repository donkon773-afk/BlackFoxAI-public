param(
    [Parameter(Mandatory=$true)][string]$AgentDir,
    [Parameter(Mandatory=$true)][string]$SessionUser,
    [Parameter(Mandatory=$true)][string]$StartupFile,
    [Parameter(Mandatory=$true)][int]$ExpectedPid
)
$ErrorActionPreference = 'Stop'
$agentRoot = [IO.Path]::GetFullPath($AgentDir)
$statusFile = Join-Path $agentRoot 'elevation-status.json'
try {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Administrator token required; accept the standard Windows UAC prompt.' }
    $launcher = Join-Path $agentRoot 'start-agent.vbs'
    if (-not (Test-Path -LiteralPath $launcher)) { throw 'Existing agent launcher not found.' }
    $process = Get-CimInstance Win32_Process -Filter "ProcessId=$ExpectedPid"
    if (-not $process -or $process.CommandLine -notlike "*$agentRoot*node_agent.py*") { throw 'Agent process changed; refusing to stop a different process.' }
    if ($process.SessionId -eq 0) { throw 'An interactive user session is required for GUI.' }
    $backupDir = Join-Path $agentRoot ('backups\elevation-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
    New-Item -ItemType Directory -Path $backupDir | Out-Null
    if (Test-Path -LiteralPath $StartupFile) { Copy-Item -LiteralPath $StartupFile -Destination (Join-Path $backupDir 'Startup-BlackFoxAgent.vbs') }
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\wscript.exe" -Argument ('//B "' + $launcher + '"') -WorkingDirectory $agentRoot
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $SessionUser
    $taskPrincipal = New-ScheduledTaskPrincipal -UserId $SessionUser -LogonType Interactive -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName 'BlackFoxAgent-Interactive-Admin' -Action $action -Trigger $trigger -Principal $taskPrincipal -Settings $settings -Description 'BlackFox signed node agent; elevated interactive session for GUI. No password stored.' -Force | Out-Null
    # Startup now requests the registered task, avoiding a second unelevated agent.
    $startupContent = 'CreateObject("WScript.Shell").Run "schtasks.exe /Run /TN BlackFoxAgent-Interactive-Admin", 0, False'
    [IO.File]::WriteAllText($StartupFile, $startupContent, [Text.Encoding]::ASCII)
    Stop-Process -Id $ExpectedPid
    Start-Sleep -Seconds 1
    Start-ScheduledTask -TaskName 'BlackFoxAgent-Interactive-Admin'
    @{ok=$true;task='BlackFoxAgent-Interactive-Admin';backup=$backupDir;session_user=$SessionUser;interactive=$true} | ConvertTo-Json | Set-Content -LiteralPath $statusFile -Encoding UTF8
} catch {
    @{ok=$false;error=$_.Exception.Message} | ConvertTo-Json | Set-Content -LiteralPath $statusFile -Encoding UTF8
    exit 1
}
