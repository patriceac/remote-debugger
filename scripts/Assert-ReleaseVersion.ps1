#Requires -Version 7.0
param([switch]$Android, [string]$SdkRoot, [string]$InstallerPath)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
if (!$Android) {
    . "$PSScriptRoot\WindowsRust.ps1"
    $version = Get-WindowsClientVersion
    $desktop = Get-Item -LiteralPath "$root/artifacts/release/RemoteDebugger.exe"
    Assert-WindowsNativeImage $desktop.FullName
    $build = Get-Content -Raw -LiteralPath "$root/artifacts/release/build-info.json" | ConvertFrom-Json
    $commit = & git -C $root rev-parse HEAD
    if ($LASTEXITCODE -or $commit -cnotmatch '^[0-9a-f]{40}$' -or
        ($build.PSObject.Properties['localTrial'] -and $build.localTrial -ne $false) -or
        $desktop.VersionInfo.Comments -eq 'RemoteDebugger.Windows.standby-v1' -or
        $build.sourceDirty -isnot [bool] -or $build.sourceDirty -or $build.sourceCommit -cne $commit -or
        $build.version -cne $version -or $build.executableSha256 -cne (Get-FileHash -LiteralPath $desktop.FullName).Hash) {
        throw 'Packaging requires a clean signed public Windows release from this revision.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $desktop.FullName
    if ($desktop.VersionInfo.ProductVersion.Split('+')[0] -cne $version -or
        $desktop.VersionInfo.FileVersionRaw -ne [version]"$version.0" -or
        !$signature.SignerCertificate -or $signature.Status -eq 'HashMismatch') {
        throw "Build and sign the Windows client at $version before packaging a release."
    }
    if (!$InstallerPath) { return }
    $setup = Get-Item -LiteralPath $InstallerPath
    $publisher = Get-AuthenticodeSignature -LiteralPath $setup.FullName
    # Inno Setup pads the version resource with spaces.
    if ($setup.VersionInfo.ProductVersion.Trim() -cne $version -or $setup.VersionInfo.FileVersionRaw -ne [version]"$version.0" -or
        $publisher.Status -eq 'HashMismatch' -or
        $publisher.SignerCertificate.Thumbprint -ne $signature.SignerCertificate.Thumbprint) {
        throw "The signed Windows installer must match the release at $version."
    }
    return
}
$version = (Get-Content -LiteralPath "$root/mobile/gradle.properties" -Raw | ConvertFrom-StringData).rdVersion
if (!$SdkRoot) { $SdkRoot = $env:ANDROID_HOME ?? (Join-Path $env:LOCALAPPDATA 'Android/Sdk') }
$parsed = [version]$version
$code = $parsed.Major * 1000000 + $parsed.Minor * 1000 + $parsed.Build
foreach ($variant in 'Android','Receiver') {
    $apk = Get-Item -LiteralPath "$root/artifacts/android/RemoteDebugger-$version-$variant.apk"
    $package = (& "$SdkRoot/build-tools/36.0.0/aapt.exe" dump badging $apk.FullName)[0]
    if (!$package -or !$package.StartsWith("package: name='com.patrice.remotedebugger' versionCode='$code' versionName='$version' ") -or $apk.Length -gt 16MB) {
        throw "$variant APK does not match Android $version or exceeds the installer size limit."
    }
    $signature = & "$SdkRoot/build-tools/36.0.0/apksigner.bat" verify --print-certs $apk.FullName
    $cert = $signature | Where-Object { $_ -match '^Signer #1 certificate SHA-256 digest:' }
    if ($LASTEXITCODE -ne 0 -or !$cert) { throw "Invalid $variant signature." }
    if ($variant -eq 'Android') { $signer = $cert; continue }
    if ($cert -cne $signer) { throw 'Android installers must share their signing identity.' }
    $zip = [IO.Compression.ZipFile]::OpenRead($apk.FullName)
    try {
        if ($zip.Entries.FullName -match '\.(rdphone|rdadmin|rdrelay|pfx|p12)$') { throw 'Private setup material in the shared installer.' }
    } finally { $zip.Dispose() }
}
Write-Host "Verified both Android packages at $version."
