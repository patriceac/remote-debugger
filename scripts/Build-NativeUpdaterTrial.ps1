#Requires -Version 7.0
# Build an isolated, signed pair. Never replace the service or the installer's embedded payload.
[CmdletBinding()]
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::MachineName -ne 'PC-PATRICE') { throw 'This staging build is for PC-PATRICE only.' }
$root = Split-Path $PSScriptRoot
$rust = Join-Path $root 'artifacts\rust'
$stage = Join-Path $root 'artifacts\dogfood\0127\native-updater'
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

function Get-VerifiedImage([string]$Path, [string]$Hash, [string]$Kind = 'sidecar') {
    $file = Get-Item -LiteralPath $Path
    $version = $file.VersionInfo
    if ($Kind -eq 'sidecar' -and ($version.ProductName -cne 'RemoteDebugger.Updater' -or
        $version.OriginalFilename -cne 'RemoteDebugger.Updater.dll' -or
        $version.FileVersionRaw -ne [version]'1.2.0.0' -or $version.FileVersion -cne '1.2.0.0')) {
        throw "Unexpected updater identity in $Path"
    }
    $digest = & $probe $Path $pin $Kind
    if ($LASTEXITCODE -or $digest -cnotmatch '^[A-F0-9]{64}$' -or $Hash -cne $digest) {
        throw "Pinned verification failed for $Path"
    }
    [ordered]@{ name = $file.Name; version = $version.FileVersion; bytes = $file.Length; sha256 = $digest }
}

function New-SignedSidecar([string]$Crate, [string]$Name) {
    $dest = Join-Path $pair $Name
    [IO.File]::Copy("$release\rd-$Crate.exe", $dest, $false)
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $dest -SkipRecovery
    if ($signed.PublisherSha256 -cne $pin -or (Get-FileHash -LiteralPath $signed.PublicCertificate).Hash -cne $pin) {
        throw 'Staged sidecar publisher does not match the installed publisher.'
    }
    Get-VerifiedImage $dest $signed.Sha256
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
    $probe = "$env:CARGO_TARGET_DIR\verify-trial.exe"
    $source = @'
use std::{io, path::Path};
fn main() -> io::Result<()> {
    let a: Vec<_> = std::env::args().skip(1).collect();
    if a.len() != 3 { return Err(io::ErrorKind::InvalidInput.into()); }
    let path = Path::new(&a[0]);
    let held = rd_update_job::pin_file(path)?;
    if a[2] == "app" {
        let p = rd_update_job::Product::inspect(path, &a[1])?;
        if !p.standby || p.version != "0.12.7.0" { return Err(io::ErrorKind::InvalidData.into()); }
    } else {
        rd_update_job::verify_pinned(path, &a[1])?;
    }
    println!("{}", rd_update_job::digest(held)?);
    Ok(())
}
'@
    $deps = Get-ChildItem -LiteralPath $release -Recurse -Include '*.rlib', '*.dll' | Select-Object -ExpandProperty DirectoryName -Unique | ForEach-Object { "-Ldependency=$_" }
    $source | & "$env:CARGO_HOME\bin\rustc.exe" --edition=2024 - --crate-name rd_trial_check -Cpanic=abort -Copt-level=s @deps -Clto "--extern=rd_update_job=$release\librd_update_job.rlib" -o $probe
    if ($LASTEXITCODE) { throw 'Offline signature verifier build failed.' }

    $app = Get-VerifiedImage "$install\RemoteDebugger.exe" $info.executableSha256 app
    $support = Get-VerifiedImage "$install\Support\RemoteDebugger.Support.exe" $app.sha256 app
    $oldJob = Get-VerifiedImage "$install\Updater\RemoteDebugger.UpdateJob.exe" $info.payloadSha256.UpdateJob
    $oldScheduler = Get-VerifiedImage "$install\Updater\RemoteDebugger.Updater.exe" $info.updaterSha256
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
