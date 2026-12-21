#Requires -Version 7.0
param(
    [string]$SdkRoot = $(if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA 'Android/Sdk' }),
    [string]$SigningDirectory = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/android-signing'),
    [string]$MobileControllerKeyPath = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/mobile-controller.sha256'),
    [string]$ControllerActivationPath = (Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build/controller-activation.rdphone'),
    [switch]$Publish
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'MobileControllerBuild.ps1')
$mobileControllerKey = Read-MobileControllerKeySha256 -Path $MobileControllerKeyPath
if ($Publish -and !$mobileControllerKey) { throw 'Publishing requires the approved controller fingerprint.' }
$gradleArguments = @(':app:assembleRelease', '--console=plain', "-PmobileControllerKeySha256=$mobileControllerKey")
if (Test-Path -LiteralPath $ControllerActivationPath -PathType Leaf) {
    $activation = Get-Item -LiteralPath $ControllerActivationPath
    if (!$mobileControllerKey -or $activation.Length -gt 16384) { throw 'Invalid controller activation file or approved key.' }
    $sealed = Get-Content -LiteralPath $activation.FullName -Raw | ConvertFrom-Json
    if ($sealed.format -cne 'RemoteDebugger.ProtectedSetup.v1' -or
        @($sealed.psobject.Properties.Name | Where-Object { $_ -cnotin @('format','profileId','salt','nonce','ciphertext','tag') }).Count) {
        throw 'Only the passphrase-protected mobile activation file can be packaged.'
    }
    $activationArgument = '-PcontrollerActivationFile=' + $activation.FullName
}
$root = Split-Path $PSScriptRoot
$mobile = Join-Path $root 'mobile'
$artifact = Join-Path $root 'artifacts/android'
[xml]$buildProperties = Get-Content -LiteralPath (Join-Path $root 'Directory.Build.props') -Raw
$version = [string]$buildProperties.Project.PropertyGroup.Version
if ([string]::IsNullOrWhiteSpace($version)) { throw 'Directory.Build.props does not define Version.' }
$apksigner = Join-Path $SdkRoot 'build-tools/36.0.0/apksigner.bat'
if (!(Test-Path -LiteralPath $apksigner -PathType Leaf)) { throw 'Android SDK build tools 36.0.0 are required.' }
$keytool = if ($env:JAVA_HOME) { Join-Path $env:JAVA_HOME 'bin/keytool.exe' } else { (Get-Command keytool.exe).Source }
$androidHomeBefore = $env:ANDROID_HOME
$env:ANDROID_HOME = $SdkRoot
$unsigned = Join-Path $mobile 'app/build/outputs/apk/release/app-release-unsigned.apk'
$unsignedReceiver = $unsigned
Push-Location $mobile
try {
    & './gradlew.bat' @gradleArguments
    if ($LASTEXITCODE -ne 0) { throw 'Android Release build failed.' }
    if ($activationArgument) {
        $unsignedReceiver = Join-Path $mobile 'app/build/receiver-unsigned.apk'
        Copy-Item -LiteralPath $unsigned -Destination $unsignedReceiver -Force
        & './gradlew.bat' @gradleArguments $activationArgument
        if ($LASTEXITCODE -ne 0) { throw 'Android controller build failed.' }
    }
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
    $apk = Join-Path $artifact "RemoteDebugger-$version-Android.apk"
    $receiverApk = Join-Path $artifact "RemoteDebugger-$version-Receiver.apk"
    foreach ($output in @($receiverApk, $apk)) {
        $inputApk = if ($output -eq $receiverApk) { $unsignedReceiver } else { $unsigned }
        & $apksigner sign --ks $keystore --ks-key-alias remote-debugger --ks-pass env:RD_MOBILE_SIGNING_PASSWORD --in $inputApk --out $output
        if ($LASTEXITCODE -ne 0) { throw 'Android APK signing failed.' }
        & $apksigner verify --print-certs $output
        if ($LASTEXITCODE -ne 0) { throw 'Android APK did not verify.' }
        Get-FileHash -LiteralPath $output -Algorithm SHA256
    }
} finally { Remove-Item Env:RD_MOBILE_SIGNING_PASSWORD -ErrorAction SilentlyContinue }

& "$PSScriptRoot\Dev-Recovery.ps1" -Action Refresh
if ($Publish) {
    & "$PSScriptRoot\Assert-ReleaseVersion.ps1" -SdkRoot $SdkRoot -ForPublication
    $relay = Join-Path $root 'relay'
    $release = Join-Path $relay 'android-release'
    $metadata = Get-Content (Join-Path $mobile 'app/build/outputs/apk/release/output-metadata.json') -Raw | ConvertFrom-Json
    $build = $metadata.elements[0]
    if ($metadata.applicationId -cne 'com.patrice.remotedebugger' -or $build.versionName -cne $version -or
        (Get-Item $apk).Length -gt 16MB) { throw 'Unexpected Android release metadata or size.' }
    Copy-Item -LiteralPath $apk -Destination (Join-Path $release 'latest.apk') -Force
    Copy-Item -LiteralPath $receiverApk -Destination (Join-Path $release 'receiver.apk') -Force
    @{
        versionCode = $build.versionCode
        versionName = $version
        size = (Get-Item $apk).Length
        sha256 = (Get-FileHash -LiteralPath $apk -Algorithm SHA256).Hash
    } | ConvertTo-Json -Compress | Set-Content -LiteralPath (Join-Path $release 'latest.json') -Encoding utf8NoBOM
    Push-Location $relay
    try {
        & './node_modules/.bin/wrangler.cmd' deploy
        if ($LASTEXITCODE -ne 0) { throw 'Android release deployment failed.' }
    } finally { Pop-Location }
}
