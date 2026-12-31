#Requires -Version 7.0
# Build an isolated, signed pair. Never replace the service or the installer's embedded payload.
[CmdletBinding()]
param([ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')][string]$StageName)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::MachineName -ne 'PC-PATRICE') { throw 'This staging build is for PC-PATRICE only.' }
$root = Split-Path $PSScriptRoot
$rust = Join-Path $root 'artifacts\rust'
$parent = Join-Path $root 'artifacts\dogfood\0127'
if ($StageName) { $parent = Join-Path $parent $StageName }
$stage = Join-Path $parent 'native-updater'
foreach ($directory in $parent, $stage) {
    if ([IO.Directory]::CreateDirectory($directory).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected redirected stage.' }
}
$install = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'RemoteDebugger'
$info = Get-Content -LiteralPath "$install\build-info.json" -Raw | ConvertFrom-Json
$service = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\RemoteDebuggerUpdater'
$pin = (Get-FileHash -LiteralPath "$install\RemoteDebugger.publisher.cer").Hash
if ($pin -cne '772169E21DEBE5D4E39D74BE04F168038C539552844CA06F86766A5FAEAD36EC' -or
    $info.localTrial -isnot [bool] -or !$info.localTrial -or $info.version -cne '0.12.7' -or
    $info.updaterSha256 -cne $info.payloadSha256.Updater -or $service.Start -ne 2 -or
    $service.Type -ne 16 -or $service.ObjectName -ne 'LocalSystem' -or
    $service.ImagePath -ne ('"{0}\Updater\RemoteDebugger.Updater.exe"' -f $install)) {
    throw 'The installed publisher, trial metadata or service registration has changed.'
}

function Get-VerifiedImage([string]$Path, [string]$Hash, [string]$Role) {
    $file = Get-Item -LiteralPath $Path
    $digest = & $probe image $Role $Path
    if ($LASTEXITCODE -or $digest -cnotmatch '^[A-F0-9]{64}$' -or $Hash -cne $digest) {
        throw "Pinned verification failed for $Path"
    }
    [ordered]@{ name = $file.Name; version = $file.VersionInfo.FileVersion; bytes = $file.Length; sha256 = $digest }
}

function New-SignedSidecar([string]$Crate, [string]$Name) {
    $dest = Join-Path $pair $Name
    [IO.File]::Copy("$release\rd-$Crate.exe", $dest, $false)
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $dest -SkipRecovery
    if ($signed.PublisherSha256 -cne $pin -or (Get-FileHash -LiteralPath $signed.PublicCertificate).Hash -cne $pin) {
        throw 'Staged sidecar publisher does not match the installed publisher.'
    }
    $role = if ($Crate -eq 'update-job') { 'UpdateJob' } else { 'Updater' }
    Get-VerifiedImage $dest $signed.Sha256 $role
}

function Test-JobPin([string]$Path, [string]$Hash) {
    # rd-updater's env!("JOB_SHA256") is a literal embedded in the signed image.
    $bytes = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Path))
    $bytes.Contains($Hash, [StringComparison]::Ordinal)
}

$original = @{}
foreach ($key in 'CARGO_HOME','CARGO_TARGET_DIR','RUSTUP_HOME','RD_UPDATER_JOB','PATH') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    $env:CARGO_HOME = "$rust\cargo"
    $env:RUSTUP_HOME = "$rust\rustup"
    $env:CARGO_TARGET_DIR = "$rust\native-updater-trial-target"
    $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    $cargo = "$env:CARGO_HOME\bin\cargo.exe"
    & $cargo build --manifest-path "$root\src\native\update-job\Cargo.toml" --release --locked --offline
    if ($LASTEXITCODE) { throw 'Rust update job build failed.' }

    # Reuse the job's cache-only WinTrust/CMS and publisher checks without ever
    # executing a staged image or the installation. Keep the probe build-local.
    $release = "$env:CARGO_TARGET_DIR\release"
    $probe = & "$PSScriptRoot\Build-TrialVerifier.ps1"
    $app = Get-VerifiedImage "$install\RemoteDebugger.exe" $info.executableSha256 Host
    $support = Get-VerifiedImage "$install\Support\RemoteDebugger.Support.exe" $app.sha256 Host
    $jobRole = if ($info.PSObject.Properties['desktopSha256']) { 'UpdateJob' } else { 'PreviousJob' }
    $oldJob = Get-VerifiedImage "$install\Updater\RemoteDebugger.UpdateJob.exe" $info.payloadSha256.UpdateJob $jobRole
    $oldScheduler = Get-VerifiedImage "$install\Updater\RemoteDebugger.Updater.exe" $info.updaterSha256 Updater
    if (!(Test-JobPin "$install\Updater\$($oldScheduler.name)" $oldJob.sha256)) {
        throw 'The installed scheduler and job do not form the expected pair.'
    }

    # Use a fresh directory every time. Only an atomically completed validation
    # report identifies the pair, so an interrupted build cannot mix releases.
    $id = 'pair-' + [guid]::NewGuid().ToString('N')
    $pair = Join-Path $stage $id
    New-Item -ItemType Directory -Path $pair | Out-Null
    $job = New-SignedSidecar 'update-job' 'RemoteDebugger.UpdateJob.exe'
    $env:RD_UPDATER_JOB = Join-Path $pair $job.name
    $held = [IO.File]::OpenRead($env:RD_UPDATER_JOB)
    try {
        $manifest = "$root\src\native\updater\Cargo.toml"
        & $cargo build --manifest-path $manifest --release --locked --offline
        if ($LASTEXITCODE) { throw 'Rust scheduler build failed.' }
        $scheduler = New-SignedSidecar 'updater' 'RemoteDebugger.Updater.exe'
        $image = Join-Path $pair $scheduler.name
        if (!(Test-JobPin $image $job.sha256) -or
            ($job.sha256 -cne $oldJob.sha256 -and (Test-JobPin $image $oldJob.sha256)) -or
            (Get-FileHash -LiteralPath $env:RD_UPDATER_JOB).Hash -cne $job.sha256) {
            throw 'The staged scheduler must pin only the new signed job.'
        }
        & $cargo test --manifest-path $manifest --release --locked --offline
        if ($LASTEXITCODE) { throw 'Offline scheduler checks failed.' }
    } finally { $held.Dispose() }

    $report = [ordered]@{
        computer = [Environment]::MachineName; checkedUtc = [DateTime]::UtcNow.ToString('O')
        localTrial = $true; stagedOnly = $true; directory = $id; publisherSha256 = $pin
        installed = @{ app = $app; support = $support; job = $oldJob; scheduler = $oldScheduler; registrationMatches = $true }
        staged = @{ job = $job; scheduler = $scheduler; embeddedJobSha256 = $job.sha256 }
        verification = 'Offline pinned signatures, product metadata, file digests, scheduler job pins and scheduler unit tests'
        deploymentAllowed = $false
        reason = 'Installed application embeds the prior pair. Requires a guarded whole-payload upgrade with rollback and service tests.'
    }
    $tmp = Join-Path $stage "$id.json.tmp"
    $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $tmp -Encoding utf8NoBOM
    [IO.File]::Move($tmp, "$stage\validation.json", $true)
    [pscustomobject]@{ Pair = $pair; Report = "$stage\validation.json"; Job = $job.sha256; Scheduler = $scheduler.sha256 }
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
}
