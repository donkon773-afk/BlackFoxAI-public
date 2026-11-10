param(
    [Parameter(Mandatory = $true)][string] $SourceBinary,
    [Parameter(Mandatory = $true)][string] $ExpectedSha512,
    [Parameter(Mandatory = $true)][string] $StatusFile
)

$ErrorActionPreference = 'Stop'
$state = Join-Path $env:LOCALAPPDATA 'BlackFoxSkyWorker'
$target = Join-Path $state 'agy.exe'

try {
    New-Item -ItemType Directory -Force -Path $state | Out-Null
    $hash = (Get-FileHash -LiteralPath $SourceBinary -Algorithm SHA512).Hash.ToLowerInvariant()
    if ($hash -ne $ExpectedSha512.ToLowerInvariant()) { throw 'Antigravity CLI checksum mismatch' }
    if (-not (Test-Path -LiteralPath $target) -or
        (Get-FileHash -LiteralPath $target -Algorithm SHA512).Hash.ToLowerInvariant() -ne $hash) {
        Copy-Item -LiteralPath $SourceBinary -Destination $target -Force
    }
    Set-Content -LiteralPath $StatusFile -Value 'ok' -Encoding ascii
} catch {
    Set-Content -LiteralPath $StatusFile -Value 'failed' -Encoding ascii
    exit 1
}
