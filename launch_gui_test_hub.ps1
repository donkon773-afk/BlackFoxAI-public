param(
    [Parameter(Mandatory=$true)][string]$GuiPython,
    [ValidateRange(1024,65535)][int]$Port = 18765
)
$ErrorActionPreference = 'Stop'
if ($Port -eq 8765) { throw 'Use a test port; 8765 is production.' }
$guiRuntime = (Resolve-Path -LiteralPath $GuiPython).Path
$env:BLACKFOX_GUI_BACKEND = 'human'
$env:BLACKFOX_GUI_PYTHON = $guiRuntime
$env:BLACKFOX_DATA = Join-Path $PSScriptRoot 'data-gui-test'
$hubEntry = Join-Path $PSScriptRoot 'hub_server.py'
New-Item -ItemType Directory -Force -Path $env:BLACKFOX_DATA | Out-Null
$outputLog = Join-Path $env:BLACKFOX_DATA 'hub.stdout.log'
$errorLog = Join-Path $env:BLACKFOX_DATA 'hub.stderr.log'
$process = Start-Process -FilePath 'python' -ArgumentList @('-u', ('"' + $hubEntry + '"'), "$Port") -WorkingDirectory $PSScriptRoot -WindowStyle Hidden -RedirectStandardOutput $outputLog -RedirectStandardError $errorLog -PassThru
Write-Output "Test hub PID=$($process.Id), port=$Port. Complete first-run setup in its browser UI."
