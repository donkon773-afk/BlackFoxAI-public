# Собирает программу и кладёт её в dist. Если рядом есть docs/guide-src, сначала обновляет страницы.
$ErrorActionPreference = 'Stop'
$guide = Join-Path $PSScriptRoot '..\..\docs\guide-src\build.py'
$out = Join-Path ([IO.Path]::GetTempPath()) ('bf-atlas-' + [guid]::NewGuid())
Push-Location $PSScriptRoot
try {
    if (Test-Path $guide) {
        python -B $guide $out
        if ($LASTEXITCODE) { throw 'Страницы атласа не собрались' }
        New-Item pages -ItemType Directory -Force | Out-Null
        Copy-Item (Join-Path $out 'atlas\*.html') pages
        Remove-Item $out -Recurse
    }
    # Без этого в exe остаются пути с диска того, кто собирал.
    $cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $env:CARGO_ENCODED_RUSTFLAGS = @('-Ctarget-feature=+crt-static', "--remap-path-prefix=$cargo=cargo", "--remap-path-prefix=$PSScriptRoot=atlas-app") -join [char]0x1f
    cargo build --release --locked
    if ($LASTEXITCODE) { throw 'Программа не собралась' }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    New-Item dist -ItemType Directory -Force | Out-Null
    Copy-Item (Join-Path $target 'release\BlackFoxAtlas.exe') dist
    Get-Item dist\BlackFoxAtlas.exe | Select-Object Name, Length
} finally { $env:CARGO_ENCODED_RUSTFLAGS = $null; Pop-Location }
