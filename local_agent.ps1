<#
  Агент узла на ПК хаба для NeuroLaB (local_pc → 127.0.0.1:8766), без приложения BlackFox.

    .\local_agent.ps1 -Install   — задача в планировщике при входе в систему + запуск сейчас
    .\local_agent.ps1 -Start     — запустить задачу сейчас
    .\local_agent.ps1 -Remove    — остановить и удалить задачу
    .\local_agent.ps1 -Status    — состояние

  Код агента — %LOCALAPPDATA%\BlackFoxAgent\node_agent.py (закоммиченная версия, не рабочая
  копия репозитория). Секрет кластера local_agent_run.py берёт из data\secrets.json при старте.
  Приложение BlackFox (blackfox-core) при этом не запускать: оно тоже занимает 8766.
#>
param([switch]$Install, [switch]$Start, [switch]$Remove, [switch]$Status)

$ErrorActionPreference = "Stop"
$Dir  = Split-Path -Parent $MyInvocation.MyCommand.Definition
$Name = "BlackFox Local Agent (NeuroLaB)"
$Port = 8766

function Get-Pyw {
  @("$env:LOCALAPPDATA\Programs\Python\Python312\pythonw.exe",
    (Get-Command pythonw.exe -ErrorAction SilentlyContinue).Source) |
    Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
}

function Test-Agent {
  try { [bool](Invoke-RestMethod "http://127.0.0.1:$Port/actions" -TimeoutSec 2).actions.shell } catch { $false }
}

if ($Install) {
  $pyw = Get-Pyw
  if (-not $pyw) { throw "pythonw.exe не найден." }
  $action   = New-ScheduledTaskAction -Execute $pyw -Argument "`"$Dir\local_agent_run.py`"" -WorkingDirectory $Dir
  $trigger  = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
                -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
  $principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
  Register-ScheduledTask -TaskName $Name -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
  Write-Host "[+] Задача «$Name» создана: агент стартует при входе в систему." -ForegroundColor Green
  $Start = $true
}
if ($Start) {
  if (Test-Agent) { Write-Host "[*] Агент уже отвечает на 127.0.0.1:$Port." }
  else {
    Start-ScheduledTask -TaskName $Name
    foreach ($i in 1..20) { if (Test-Agent) { break }; Start-Sleep 1 }
    if (Test-Agent) { Write-Host "[+] Агент запущен: 127.0.0.1:$Port." -ForegroundColor Green }
    else { Write-Host "[!] Агент не ответил за 20 с — см. data\local_agent.log" -ForegroundColor Red }
  }
}
elseif ($Remove) {
  if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $Name -Confirm:$false
    Write-Host "[-] Задача удалена, агент остановлен." -ForegroundColor Yellow
  } else { Write-Host "[*] Задачи и так нет." }
}
elseif (-not $Install) {
  $t = Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
  Write-Host ("[*] Автозапуск: " + $(if ($t) { "включён (задача — $($t.State))" } else { "выключен. Включить: .\local_agent.ps1 -Install" }))
  Write-Host ("[*] Агент сейчас: " + $(if (Test-Agent) { "отвечает на 127.0.0.1:$Port" } else { "не отвечает" }))
}
