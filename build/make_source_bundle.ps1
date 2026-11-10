<#
.SYNOPSIS
  Пакет исходников проекта (B14): dist\blackfox-src-<версия>-<дата>.zip.

  Берётся строго `git archive HEAD` — рабочая папка не читается, поэтому в архив
  физически не могут попасть data/ (конфиг, секреты, сертификаты, файлы
  пользователей), .venv, target, node_modules и прочее из .gitignore.
  Внутрь кладётся README_BUNDLE.md (версия, коммит, дата, как восстановить),
  рядом — SHA256. В конце скрипт распаковывает архив во временную папку и
  проверяет, что в нём нет ни одного файла, подпадающего под .gitignore.

.EXAMPLE
  .\build\make_source_bundle.ps1
  .\build\make_source_bundle.ps1 -Verify   # дополнительно: pytest на распакованной копии
#>
[CmdletBinding()]
param(
    [string]$OutDir,
    [switch]$Verify
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$dirty = git status --porcelain
if ($dirty) { Write-Warning "В рабочей папке есть незакоммиченные изменения — в пакет попадёт только HEAD:`n$dirty" }

$commit = (git rev-parse --short HEAD).Trim()
$date = Get-Date -Format 'yyyyMMdd'
$conf = Get-Content (Join-Path $root 'app\src-tauri\tauri.conf.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$version = $conf.version
$name = "blackfox-src-$version-$date-$commit"
$work = Join-Path $env:TEMP "bf-bundle\$name"
if (Test-Path $work) { Remove-Item $work -Recurse -Force }
New-Item -ItemType Directory -Force -Path $work | Out-Null

Write-Host "[1/4] git archive HEAD ($commit) → $work"
$tar = Join-Path $env:TEMP "bf-bundle\$name.tar"
git archive --format=tar -o $tar HEAD
if ($LASTEXITCODE) { throw "git archive завершился с кодом $LASTEXITCODE" }
tar -xf $tar -C $work
Remove-Item $tar -Force

$readme = @"
# BlackFox AI Workstation — пакет исходников

- Версия приложения: $version
- Коммит: $commit ($(git log -1 --format=%cI HEAD))
- Собрано: $(Get-Date -Format 'yyyy-MM-dd HH:mm') на $env:COMPUTERNAME

## Что внутри
Полное дерево репозитория на момент коммита: ядро (hub_server.py, node_agent.py,
security_store.py, blackfox_core.py, hub_files.py), интерфейс web/, оболочка
Tauri app/, сборка build/, тесты tests/, документация docs/ и CLUSTER_MANUAL.md,
протокол команды .agent-sync/.

Секретов нет по построению: data/ (конфиг, пароли, секрет кластера,
сертификаты, ключ updater'а) в архив не входит.

## Как восстановить
1. Распаковать в папку без кириллицы в пути (например C:\BlackFox).
2. ``git init && git add -A && git commit -m "restore $commit"`` — по желанию.
3. Дальше — docs/HANDOVER_PROMPT.md, раздел «Поднять всё локально за 10 минут».

Быстрая проверка: ``python hub_server.py 8791`` (пустая data/ создастся сама),
открыть http://127.0.0.1:8791/, задать пароли. Тесты: ``python -m pytest``.

**Важно про порт 8765.** В архиве нет data/ — это чистая копия, а не перенос
установки. Если на этом же ПК уже работает боевой хаб (порт 8765, HTTPS),
``launch_hub.ps1`` из архива его не заменит: он увидит занятый порт и просто
откроет адрес уже работающего хаба. Чтобы поднять вторую, независимую копию —
запускайте на другом порту (``python hub_server.py 8791``). Чтобы перенести
боевую установку целиком — скопируйте папку data/ (конфиг, пароли, секрет
кластера, сертификаты) отдельно: в архив она не входит намеренно.
"@
[System.IO.File]::WriteAllText((Join-Path $work 'README_BUNDLE.md'), $readme, (New-Object System.Text.UTF8Encoding($false)))

Write-Host "[2/4] Проверка на файлы из .gitignore"
$bad = Get-ChildItem $work -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($work.Length + 1).Replace('\', '/')
    if ($rel -eq 'README_BUNDLE.md') { return }
    $ignored = git check-ignore -q -- $rel; if ($LASTEXITCODE -eq 0) { $rel }
}
if ($bad) { throw "В пакет попали игнорируемые файлы:`n$($bad -join "`n")" }
if (Test-Path (Join-Path $work 'data')) { throw "В пакете есть data/ — недопустимо" }

$zip = Join-Path $OutDir "$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Write-Host "[3/4] Архив: $zip"
Compress-Archive -Path (Join-Path $work '*') -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $name.zip" | Set-Content -Encoding ascii "$zip.sha256"
Write-Host "      SHA256: $hash ($([math]::Round((Get-Item $zip).Length / 1MB, 2)) МБ)"

if ($Verify) {
    Write-Host "[4/4] pytest на распакованной копии"
    Push-Location $work
    try {
        & python -m pytest -q
        if ($LASTEXITCODE) { throw "pytest на копии не прошёл" }
    } finally { Pop-Location }
} else {
    Write-Host "[4/4] Проверка pytest пропущена (-Verify)"
}
Remove-Item $work -Recurse -Force
Write-Host "Готово: $zip"
