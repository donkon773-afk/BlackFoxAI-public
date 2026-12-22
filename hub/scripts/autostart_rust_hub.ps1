<#
  Автозапуск Rust-хаба BlackFox AI Workstation (bf-hub.exe) при входе в систему — замена autostart_hub.ps1.

    .\autostart_rust_hub.ps1 -Install   — включить (задача в планировщике; заменяет задачу Python-хаба с тем же именем)
    .\autostart_rust_hub.ps1 -Remove    — выключить
    .\autostart_rust_hub.ps1 -Status    — показать состояние (и чей хаб запускает задача)
    .\autostart_rust_hub.ps1 -Show      — только показать команду задачи, ничего не меняя

  Задача выполняется только когда вы вошли в систему, права администратора и пароль учётной записи не требуются.
  Задача запускает cmd.exe: переменные BLACKFOX_BASE и BLACKFOX_DATA, перенос hub.log больше 20 МБ в hub.log.1,
  bf-hub.exe с выводом в <данные>\hub.log — «Журнал хаба» работает и при запуске из планировщика.
#>
param([switch]$Install, [switch]$Remove, [switch]$Status, [switch]$Show,
      [int]$Port = 8765, [string]$HubExe = "", [string]$Base = "", [string]$Data = "", [string]$TaskName = "")

$ErrorActionPreference = "Stop"
$Dir = Split-Path -Parent $MyInvocation.MyCommand.Definition
. (Join-Path $Dir "rust_hub_common.ps1")
$P = Resolve-BfHubPaths -ScriptDir $Dir -HubExe $HubExe -Base $Base -Data $Data
$Name = if ($TaskName) { $TaskName } else { $RustHubTaskName }
$arg = "/c " + (New-BfHubCmdArgs -P $P -Port $Port)

if ($Show) {
  Write-Host "Задача:  $Name"
  Write-Host "Команда: cmd.exe $arg"
  Write-Host "Папка:   $($P.Base)"
}
elseif ($Install) {
  if (-not (Test-Path $P.Exe)) { throw "bf-hub.exe не найден: $($P.Exe)" }
  New-Item -ItemType Directory -Force -Path $P.Data | Out-Null
  $action   = New-ScheduledTaskAction -Execute "cmd.exe" -Argument $arg -WorkingDirectory $P.Base
  $trigger  = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
                -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
  $principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive -RunLevel Limited
  Register-ScheduledTask -TaskName $Name -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
  Write-Host "[+] Автозапуск включён: «$Name» запускает Rust-хаб ($($P.Exe)) при входе в систему." -ForegroundColor Green
  Write-Host "    Отключить:  .\autostart_rust_hub.ps1 -Remove"
}
elseif ($Remove) {
  if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) {
    Unregister-ScheduledTask -TaskName $Name -Confirm:$false
    Write-Host "[-] Автозапуск отключён, задача удалена." -ForegroundColor Yellow
  } else { Write-Host "[*] Автозапуск и так не настроен." }
}
else {
  $t = Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
  if ($t) {
    $a = ($t.Actions | Select-Object -First 1)
    $who = if ("$($a.Arguments)" -match 'bf-hub') { "Rust-хаб (bf-hub.exe)" } elseif ("$($a.Arguments)" -match 'hub_server\.py') { "Python-хаб (hub_server.py)" } else { "неизвестно что" }
    Write-Host "[*] Автозапуск: включён (состояние задачи — $($t.State)), запускает: $who."
  }
  else    { Write-Host "[*] Автозапуск: выключен. Включить: .\autostart_rust_hub.ps1 -Install" }
  $live = Test-BfHubPort $Port
  Write-Host ("[*] Хаб сейчас: " + $(if ($live) { "работает на порту $Port" } else { "не запущен" }))
}
