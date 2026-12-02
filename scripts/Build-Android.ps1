#Requires -Version 7.0
param(
    [string]$SdkRoot = $(if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA 'Android/Sdk' }),
    [string]$SigningDirectory = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/android-signing'),
    [string]$MobileControllerKeyPath = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/mobile-controller.sha256'),
    [string]$ControllerActivationPath = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/controller-activation.rdphone')
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'MobileControllerBuild.ps1')
$mobileControllerKey = Read-MobileControllerKeySha256 -Path $MobileControllerKeyPath
$gradleArguments = @(':app:assembleRelease', '--console=plain', "-PmobileControllerKeySha256=$mobileControllerKey")
if (Test-Path -LiteralPath $ControllerActivationPath -PathType Leaf) {
    $activation = Get-Item -LiteralPath $ControllerActivationPath
    if (!$mobileControllerKey -or $activation.Length -gt 16384) { throw 'Invalid controller activation file or approved key.' }
    $sealed = Get-Content -LiteralPath $activation.FullName -Raw | ConvertFrom-Json
    if ($sealed.format -cne 'RemoteDebugger.ProtectedSetup.v1' -or
        @($sealed.psobject.Properties.Name | Where-Object { $_ -cnotin @('format','profileId','salt','nonce','ciphertext','tag') }).Count) {
        throw 'Only the passphrase-protected mobile activation file can be packaged.'
    }
    $gradleArguments += '-PcontrollerActivationFile=' + $activation.FullName
}
$root = Split-Path $PSScriptRoot
$mobile = Join-Path $root 'mobile'
$artifact = Join-Path $root 'artifacts/android'
$version = (Get-Content -LiteralPath (Join-Path $mobile 'version.txt') -Raw).Trim()
$apksigner = Join-Path $SdkRoot 'build-tools/36.0.0/apksigner.bat'
if (!(Test-Path -LiteralPath $apksigner -PathType Leaf)) { throw 'Android SDK build tools 36.0.0 are required.' }
$keytool = if ($env:JAVA_HOME) { Join-Path $env:JAVA_HOME 'bin/keytool.exe' } else { (Get-Command keytool.exe).Source }
$androidHomeBefore = $env:ANDROID_HOME
$env:ANDROID_HOME = $SdkRoot
Push-Location $mobile
try {
    & './gradlew.bat' @gradleArguments
    if ($LASTEXITCODE -ne 0) { throw 'Android Release build failed.' }
} finally {
    Pop-Location
    $env:ANDROID_HOME = $androidHomeBefore
}

$null = New-Item -ItemType Directory -Force -Path $SigningDirectory, $artifact
$keystore = Join-Path $SigningDirectory 'remote-debugger-android.p12'
$passwordFile = Join-Path $SigningDirectory 'password.dpapi'
$protection = [Security.Cryptography.DataProtectionScope]::CurrentUser
if (!(Test-Path -LiteralPath $passwordFile -PathType Leaf)) {
    if (Test-Path -LiteralPath $keystore) { throw 'The Android release keystore exists but its protected password is missing.' }
    $plain = [Text.Encoding]::UTF8.GetBytes([Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(24)))
    try { [IO.File]::WriteAllBytes($passwordFile, [Security.Cryptography.ProtectedData]::Protect($plain, $null, $protection)) }
    finally { [Security.Cryptography.CryptographicOperations]::ZeroMemory($plain) }
}
$password = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($passwordFile), $null, $protection)
$env:RD_MOBILE_SIGNING_PASSWORD = [Text.Encoding]::UTF8.GetString($password)
[Security.Cryptography.CryptographicOperations]::ZeroMemory($password)
try {
    if (!(Test-Path -LiteralPath $keystore -PathType Leaf)) {
        $identity = @('-genkeypair','-storetype','PKCS12','-keystore',$keystore,'-alias','remote-debugger','-keyalg','RSA','-keysize','3072',
            '-validity','10000','-dname','CN=Remote Debugger Android','-storepass:env','RD_MOBILE_SIGNING_PASSWORD','-noprompt')
        & $keytool @identity
        if ($LASTEXITCODE -ne 0) { throw 'Android signing identity initialization failed.' }
    }
    $unsigned = Join-Path $mobile 'app/build/outputs/apk/release/app-release-unsigned.apk'
    $apk = Join-Path $artifact "RemoteDebugger-$version-Android.apk"
    & $apksigner sign --ks $keystore --ks-key-alias remote-debugger --ks-pass env:RD_MOBILE_SIGNING_PASSWORD --in $unsigned --out $apk
    if ($LASTEXITCODE -ne 0) { throw 'Android APK signing failed.' }
    & $apksigner verify --print-certs $apk
    if ($LASTEXITCODE -ne 0) { throw 'Android APK did not verify.' }
    Get-FileHash -LiteralPath $apk -Algorithm SHA256
} finally { Remove-Item Env:RD_MOBILE_SIGNING_PASSWORD -ErrorAction SilentlyContinue }
