#Requires -Version 7.0
[CmdletBinding()]
param(
    [switch]$RunTests,
    [switch]$Sign,
    [ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')][string]$StageName
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\WindowsRust.ps1"
$projectRoot = Split-Path $PSScriptRoot
$revision = & git -C $projectRoot rev-parse HEAD
if ($LASTEXITCODE -or $revision -cnotmatch '^[a-f0-9]{40}$') { throw 'Cannot determine the Windows source revision.' }
$version = Get-WindowsClientVersion
if ($Sign) {
    # This branch's signed installer is a private trial with a fixed recovery
    # chain. Never copy it over the public release or publish it to the feed.
    if (!$StageName) { $StageName = 'rust-' + $revision.Substring(0,8) + '-' + [guid]::NewGuid().ToString('N').Substring(0,8) }
    $null = & "$PSScriptRoot\Build-NativeUpdaterTrial.ps1" -StageName $StageName
    $null = & "$PSScriptRoot\Build-NativeDesktopTrial.ps1" -StageName $StageName
    $null = & "$PSScriptRoot\Build-GuardedNativeTrial.ps1" -StageName $StageName
    $stage = Join-Path $projectRoot "artifacts\dogfood\0127\$StageName"
    $release = Join-Path $stage 'guarded\release'
    foreach ($image in Get-ChildItem -LiteralPath "$stage\native-desktop","$stage\guarded\payload" -File -Recurse) {
        if ($image.Extension -in '.dll','.exe') { Assert-WindowsNativeImage $image.FullName }
    }
    $probe = & "$PSScriptRoot\Build-TrialVerifier.ps1"
    $report = & $probe guarded $StageName
    if ($LASTEXITCODE -or !$report -or ($report | ConvertFrom-Json).version -ne $version) {
        throw 'Signed Windows package verification failed.'
    }
} else {
    if ($StageName) { throw 'StageName selects a signed local build. Use -Sign.' }
    # The unsigned executable is useful for isolated CLI and desktop tests.
    # It cannot provision the service or replace the signed installation.
    $release = Join-Path $projectRoot 'artifacts\rust\release'
    [void][IO.Directory]::CreateDirectory($release)
    Invoke-WindowsRust {
        $env:RD_SOURCE_COMMIT = $revision
        & cargo.exe build --manifest-path "$projectRoot\src\native\windows-host\Cargo.toml" --release --locked --offline
        if ($LASTEXITCODE) { throw 'Rust Windows release build failed.' }
        Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\rd-windows-host.exe" -Destination "$release\RemoteDebugger.exe" -Force
    }
}
$executable = Join-Path $release 'RemoteDebugger.exe'
Assert-WindowsNativeImage $executable
if ((Get-Item -LiteralPath $executable).VersionInfo.ProductVersion -cne "$version+$revision" -or
    (& git -C $projectRoot rev-parse HEAD) -cne $revision) { throw 'The release revision changed during the Windows build.' }
if ($RunTests) { & "$PSScriptRoot\Test-Unit.ps1" }
[pscustomobject]@{
    Executable=$executable
    Version=$version
    Revision=$revision
    Signed=[bool]$Sign
    StageName=$StageName
    Sha256=(Get-FileHash -LiteralPath $executable).Hash
}
