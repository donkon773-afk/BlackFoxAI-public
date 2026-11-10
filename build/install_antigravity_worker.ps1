param(
    [ValidateSet('Install', 'Remove', 'Status')]
    [string] $Action = 'Install'
)

$ErrorActionPreference = 'Stop'
$taskName = 'BlackFox Sky Antigravity'
$root = Split-Path -Parent $PSScriptRoot
$worker = Join-Path $root 'sky_antigravity_worker.py'
$state = Join-Path $env:LOCALAPPDATA 'BlackFoxSkyWorker'
$logFile = Join-Path $state 'worker.log'
$agySource = Join-Path (Join-Path (Join-Path $env:LOCALAPPDATA 'agy') 'bin') 'agy.exe'
$agy = Join-Path $state 'agy.exe'

if ($Action -eq 'Status') {
    $task = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($null -eq $task) {
        Write-Output 'BlackFox Sky Antigravity: not installed'
        exit 0
    }
    $info = Get-ScheduledTaskInfo -TaskName $taskName
    if ($task.State -eq 'Running') {
        Write-Output 'BlackFox Sky Antigravity: running'
    } else {
        Write-Output "BlackFox Sky Antigravity: $($task.State), last result $($info.LastTaskResult)"
    }
    exit 0
}

if ($Action -eq 'Remove') {
    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
    }
    Write-Output 'BlackFox Sky Antigravity: removed'
    exit 0
}

$python = & python -c 'import sys; print(sys.executable)'
if ($LASTEXITCODE -ne 0 -or -not $python) { throw 'Python is unavailable' }
$pythonw = Join-Path (Split-Path -Parent $python.Trim()) 'pythonw.exe'
if (-not (Test-Path -LiteralPath $pythonw)) { throw 'pythonw.exe is unavailable' }
if (-not (Test-Path -LiteralPath $agySource)) { throw 'agy.exe is unavailable' }

# Do not register a task that will fail to authenticate against the mailbox.
& $python.Trim() $worker --check
if ($LASTEXITCODE -ne 0) { throw 'Antigravity mailbox or CLI is unavailable' }

New-Item -ItemType Directory -Force -Path $state | Out-Null
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $identity -LogonType Interactive -RunLevel Limited

# The CLI installed in a terminal can be invisible to a Task Scheduler token.
# Stage it in the shared checkout, then verify SHA-512 while copying under that token.
$bootstrap = Join-Path $PSScriptRoot 'bootstrap_antigravity_worker.ps1'
$nonce = [guid]::NewGuid().ToString('N')
$stageDir = Join-Path $PSScriptRoot 'work'
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
$stagedBinary = Join-Path $stageDir "agy-sky-bootstrap-$nonce.exe"
Copy-Item -LiteralPath $agySource -Destination $stagedBinary
$expectedSha512 = (Get-FileHash -LiteralPath $stagedBinary -Algorithm SHA512).Hash
$statusFile = Join-Path $state "bootstrap-$nonce.status"
$bootstrapName = "BlackFox Sky Bootstrap $nonce"
$bootstrapArgs = ('-NoProfile -ExecutionPolicy Bypass -File "{0}" -SourceBinary "{1}" -ExpectedSha512 {2} -StatusFile "{3}"' -f $bootstrap, $stagedBinary, $expectedSha512, $statusFile)
$bootstrapAction = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $bootstrapArgs
$bootstrapTrigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1)
$bootstrapSettings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 5)
Register-ScheduledTask -TaskName $bootstrapName -Action $bootstrapAction -Trigger $bootstrapTrigger -Principal $principal -Settings $bootstrapSettings | Out-Null
try {
    Start-ScheduledTask -TaskName $bootstrapName
    $ready = $false
    for ($i = 0; $i -lt 100; $i++) {
        if (Test-Path -LiteralPath $statusFile) {
            $ready = ((Get-Content -LiteralPath $statusFile -Raw).Trim() -eq 'ok')
            break
        }
        Start-Sleep -Seconds 2
    }
    if (-not $ready) { throw 'Antigravity CLI bootstrap failed or timed out' }
} finally {
    Stop-ScheduledTask -TaskName $bootstrapName -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $bootstrapName -Confirm:$false -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $statusFile) { Remove-Item -LiteralPath $statusFile -Force }
    if (Test-Path -LiteralPath $stagedBinary) { Remove-Item -LiteralPath $stagedBinary -Force }
}

$arguments = ('"{0}" --agy "{1}" --state "{2}" --log-file "{3}"' -f $worker, $agy, $state, $logFile)
$taskAction = New-ScheduledTaskAction -Execute $pythonw -Argument $arguments
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $identity
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $taskAction -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName $taskName
Write-Output 'BlackFox Sky Antigravity: installed and started'
