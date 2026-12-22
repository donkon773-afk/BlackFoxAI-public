# Сборка выпуска BlackFoxAI Hub для Windows x64: hub\dist\BlackFoxHub-<версия>-win-x64.zip и .sha256.
# В выпуске bf-hub.exe (веб-интерфейс и каталоги вшиты, Python не нужен) и bf-agent.exe рядом с ним:
# хаб раздаёт его узлам Windows при установке («Добавить узел») и обновлении. Подписать выпуск агента ключом
# выпуска — на работающем хабе: POST /api/release {"action": "publish", "passphrase": …} (супер-админ с повторным
# паролем; ключ — "action": "keygen"; нужна программа openssl): подписывается bf-agent.exe, лежащий рядом с bf-hub.exe.
# Запуск из корня репозитория: powershell -ExecutionPolicy Bypass -File hub\scripts\release.ps1
# Ничего никуда не публикует и хаб не запускает.

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot                       # hub\
$target = Join-Path (Split-Path -Parent $root) 'target'       # общий target монорепозитория
Set-Location (Split-Path -Parent $root)

$version = (Select-String -Path hub\crates\bf-hub\Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "BlackFoxHub-$version-win-x64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name

# cargo пишет ход сборки в stderr; при 'Stop' PowerShell 5.1 из консоли принял бы это за ошибку
$ErrorActionPreference = 'Continue'
cargo build --release --locked -p bf-hub -p bf-agent 2>&1 | ForEach-Object { "$_" }
$built = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($built -ne 0) { throw 'cargo build завершился с ошибкой' }

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($exe in 'bf-hub.exe', 'bf-agent.exe') {
    Copy-Item (Join-Path $target "release\$exe") $stage
}
# сценарии запуска вместо Python-хаба (launch/restart/stop/autostart_rust_hub.ps1)
foreach ($f in 'rust_hub_common.ps1', 'launch_rust_hub.ps1', 'launch_rust_hub.bat', 'restart_rust_hub.ps1',
               'stop_rust_hub.ps1', 'autostart_rust_hub.ps1') {
    Copy-Item (Join-Path $PSScriptRoot $f) $stage
}

foreach ($f in 'LICENSE', 'THIRD_PARTY_LICENSES.txt', 'THIRD_PARTY_NOTICES.md') { Copy-Item $f $stage }
# агент узлов macOS и Linux: хаб раздаёт его из папки рядом с bf-hub.exe
Copy-Item python-agent\node_agent.py, python-agent\shield.py $stage

$readme = @"
BlackFoxAI Hub $version — Windows x64

bf-hub.exe    — хаб: веб-интерфейс, узлы, модели, чаты. Python не нужен.
bf-agent.exe  — агент узла. Должен лежать рядом с bf-hub.exe: хаб ставит его на узлы Windows
                командой из окна «Добавить узел» и обновляет им узлы.

Запуск: положите обе программы в любую папку и запустите bf-hub.exe [порт] (по умолчанию 8765).
Данные хаба — в папке data рядом с bf-hub.exe (или BLACKFOX_DATA). При первом запуске хаб
напечатает код первичной настройки BFS-…: откройте http://127.0.0.1:8765 на этой машине и задайте
пароль владельца.

Остановка: Ctrl+C или файл data\hub.stop.<порт>.

Вместо Python-хаба (те же данные, порт 8765, вывод в data\hub.log, автозапуск): launch_rust_hub.ps1,
restart_rust_hub.ps1, stop_rust_hub.ps1, autostart_rust_hub.ps1.
"@
Set-Content -Path (Join-Path $stage 'README.txt') -Value $readme -Encoding UTF8

$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Compress-Archive в PowerShell 5.1 пишет пути с '\': пишем сами, папка $name/ в корне, разделитель '/'.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::Open($zip, 'Create')
try {
    Get-ChildItem -Recurse -File $stage | ForEach-Object {
        $entry = $name + '/' + $_.FullName.Substring($stage.Length + 1).Replace('\', '/')
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, $entry, 'Optimal') | Out-Null
    }
} finally {
    $archive.Dispose()
}
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
$size = (Get-Item $zip).Length
Set-Content -Path "$zip.sha256" -Value "$hash  $name.zip" -Encoding ASCII
Write-Output "Готово: $zip"
Write-Output "Размер: $size байт"
Write-Output "SHA-256: $hash"
