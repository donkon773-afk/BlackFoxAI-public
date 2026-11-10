param(
    [string]$JdkPath = $env:JAVA_HOME,
    [string]$SdkPath = $env:ANDROID_HOME,
    [switch]$Release,
    [switch]$DeviceTests,
    [string]$SigningDirectory = "$env:LOCALAPPDATA\BlackFox\android-signing"
)
$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath (Join-Path $JdkPath 'bin\java.exe'))) { throw 'Specify -JdkPath (JDK 17).' }
if (-not (Test-Path -LiteralPath (Join-Path $SdkPath 'platforms\android-36\android.jar'))) { throw 'Specify -SdkPath with platform android-36 and build-tools 35.0.0.' }
$env:JAVA_HOME = $JdkPath
$env:ANDROID_HOME = $SdkPath
$env:ANDROID_SDK_ROOT = $SdkPath
$sdkEscaped = $SdkPath.Replace('\','/').Replace(':','\:')
Set-Content -LiteralPath (Join-Path $PSScriptRoot 'local.properties') -Value "sdk.dir=$sdkEscaped" -Encoding utf8
Push-Location $PSScriptRoot
try {
    if ($Release) {
        $keyDir = [IO.Path]::GetFullPath($SigningDirectory)
        New-Item -ItemType Directory -Force -Path $keyDir | Out-Null
        $userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        & icacls.exe $keyDir /inheritance:r /grant:r "*${userSid}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not protect signing directory.' }
        $keyFile = Join-Path $keyDir 'blackfox-hub-release.jks'
        $passFile = Join-Path $keyDir 'password.dpapi'
        if (-not (Test-Path -LiteralPath $passFile)) {
            if (Test-Path -LiteralPath $keyFile) { throw 'Existing signing key has no password file; restore it, do not replace the key.' }
            $random = New-Object byte[] 32
            $rng = [Security.Cryptography.RandomNumberGenerator]::Create(); $rng.GetBytes($random); $rng.Dispose()
            $newPassword = [Convert]::ToBase64String($random)
            ConvertTo-SecureString $newPassword -AsPlainText -Force | ConvertFrom-SecureString | Set-Content -LiteralPath $passFile -Encoding utf8
            $newPassword = $null
        }
        $securePassword = (Get-Content -LiteralPath $passFile -Raw).Trim() | ConvertTo-SecureString
        $credential = New-Object System.Management.Automation.PSCredential('signing', $securePassword)
        $env:BLACKFOX_STORE_PASSWORD = $credential.GetNetworkCredential().Password
        $env:BLACKFOX_KEYSTORE = $keyFile
        if (-not (Test-Path -LiteralPath $keyFile)) {
            & (Join-Path $JdkPath 'bin\keytool.exe') -genkeypair -keystore $keyFile -storetype JKS -alias blackfox-hub -keyalg RSA -keysize 3072 -validity 10000 -dname 'CN=BlackFox Hub, OU=Local Android, O=BlackFox' -storepass:env BLACKFOX_STORE_PASSWORD -keypass:env BLACKFOX_STORE_PASSWORD
            if ($LASTEXITCODE -ne 0) { throw 'Signing key creation failed.' }
        }
        if ($DeviceTests) {
            & .\gradlew.bat --console=plain -PdeviceTestBuildType=release :app:testReleaseUnitTest :app:lintRelease :app:assembleRelease :app:assembleReleaseAndroidTest
        } else {
            & .\gradlew.bat --console=plain :app:testReleaseUnitTest :app:lintRelease :app:assembleRelease
        }
    } else {
        & .\gradlew.bat --console=plain :app:testDebugUnitTest :app:lintDebug :app:assembleDebug :app:assembleDebugAndroidTest
    }
    if ($LASTEXITCODE -ne 0) { throw 'Android build failed.' }
} finally {
    Remove-Item Env:BLACKFOX_STORE_PASSWORD -ErrorAction SilentlyContinue
    Remove-Item Env:BLACKFOX_KEYSTORE -ErrorAction SilentlyContinue
    Pop-Location
}
