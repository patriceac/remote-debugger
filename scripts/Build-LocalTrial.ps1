#Requires -Version 7.0
param([string]$CompilerPath, [switch]$StageOnly, [ValidatePattern('^[0-9A-F]{64}$')][string]$ReceiverFingerprint)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\ControllerCredential.ps1"
$root = Split-Path $PSScriptRoot
$version = '0.12.7'
$trial = Join-Path $root 'artifacts\dogfood\0127'
$rust = Join-Path $root 'artifacts\rust'
$job = Join-Path $trial 'job'
$payload = Join-Path $trial 'payload'
$release = Join-Path $trial 'release'
$installer = Join-Path $trial 'installer'
$app = Join-Path $release 'RemoteDebugger.exe'
$setup = Join-Path $installer "RemoteDebugger-$version-Local-Trial-Setup.exe"

if ([Environment]::MachineName -ne 'PC-PATRICE') { throw 'This trial is for PC-PATRICE only.' }
$installed = Get-AuthenticodeSignature -LiteralPath "$env:ProgramFiles\RemoteDebugger\RemoteDebugger.exe"
if (!$installed.SignerCertificate -or $installed.Status -eq 'HashMismatch') { throw 'Cannot verify the existing RD publisher.' }
$pin = $installed.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
if (!$CompilerPath) {
    $CompilerPath = @(
        (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
        (Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Inno Setup 6\ISCC.exe')
        "$root\..\Tools\InnoSetup\7.0.2\tools\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
}
if (!$CompilerPath -or !(Test-Path -LiteralPath $CompilerPath -PathType Leaf)) { throw 'Supply the Inno Setup compiler via -CompilerPath.' }

function Set-LocalTrialSignature([string]$Path, [string]$ExpectedVersion) {
    $info = (Get-Item -LiteralPath $Path).VersionInfo
    if ($info.FileVersionRaw -ne [version]"$ExpectedVersion.0") { throw "Unexpected version in $Path" }
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $Path -SkipRecovery
    if ($signed.PublisherSha256 -cne $pin -or $signed.Sha256 -cne (Get-FileHash -LiteralPath $Path).Hash) {
        throw "The signed file does not match the existing publisher or build hash for $Path"
    }
    $signed.Sha256
}

$original = @{}
foreach ($key in 'CARGO_HOME','CARGO_TARGET_DIR','RUSTUP_HOME','RD_UPDATER_JOB','PATH') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    if (Test-Path -LiteralPath "$rust\cargo\bin\cargo.exe" -PathType Leaf) {
        $env:CARGO_HOME = "$rust\cargo"
        $env:RUSTUP_HOME = "$rust\rustup"
        $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    }
    $cargo = (Get-Command cargo.exe -CommandType Application -ErrorAction Stop).Source
    New-Item -ItemType Directory -Force -Path $job,$payload,$release,$installer | Out-Null
    $options = @('-c','Release','-r','win-x64','--self-contained','true',
        '-p:PublishSingleFile=true','-p:IncludeNativeLibrariesForSelfExtract=true','-p:DebugType=none')
    if ($ReceiverFingerprint) {
        # A second signature on the application would change its wire identity. Package the
        # exact installed image and sign only the receiver-specific setup entry point.
        $controller = "$env:ProgramFiles\RemoteDebugger\RemoteDebugger.exe"
        $info = Get-Content "$release\build-info.json" -Raw | ConvertFrom-Json
        $appHash = (Get-FileHash -LiteralPath $controller).Hash
        if (!$info.localTrial -or $info.version -ne $version -or $info.executableSha256 -cne $appHash -or
            (Get-FileHash -LiteralPath $app).Hash -cne $appHash) { throw 'The installed controller and staged trial must match.' }
        $report = ((& $controller cli updater-status | Out-String | ConvertFrom-Json).devices |
            Where-Object fingerprint -EQ $ReceiverFingerprint)
        if (@($report).Count -ne 1 -or $report.version -ne '0.12.6' -or $report.updaterVersion -ne '1.1.1' -or
            $report.state -ne 'ready' -or $report.updater -cnotmatch '^[0-9A-F]{64}$') { throw 'Receiver is not ready for this trial.' }
        $stage = Join-Path $trial 'receiver-setup'
        $helper = Join-Path $stage 'RemoteDebugger.exe'
        $setup = Join-Path $installer "RemoteDebugger-$version-PC-YOLANDE2-Trial-Setup.exe"
        & dotnet publish "$root\src\RemoteDebugger\RemoteDebugger.csproj" @options "-p:Version=$version" -p:NativeStandby=true `
            "-p:TrialReceiverUpdater=$($report.updater)" "-p:TrialPayload=$appHash" -o $stage
        if ($LASTEXITCODE) { throw 'Receiver setup helper build failed.' }
        $helperHash = Set-LocalTrialSignature $helper $version
        $candidate = Join-Path $stage 'RemoteDebugger-InstallerHelper.exe'
        Copy-Item -LiteralPath $app -Destination $candidate -Force
        $probe = Start-Process -FilePath $helper -ArgumentList '--verify-payload' -WindowStyle Hidden -PassThru -Wait
        if ($probe.ExitCode -ne 0) { throw 'The signed helper rejected the trial image.' }
        if ($StageOnly) { return }
        $repair = & "$PSScriptRoot\Build-StandbyFirewall.ps1" -Trial $trial
        & $CompilerPath "/DAppVersion=$version" /DNativeStandby=1 "/DFirewallRepair=$repair" (Get-ControllerCredentialArgument) "/DTrialBootstrap=$helper" "/DReleaseDir=$release" "$root\installer\RemoteDebugger.iss"
        if ($LASTEXITCODE) { throw 'Receiver trial installer compilation failed.' }
        $setupHash = Set-LocalTrialSignature $setup $version
        [pscustomobject]@{ Installer = $setup; SHA256 = $setupHash; Version = $version; ExecutableSha256 = $appHash; HelperSha256 = $helperHash }
        return
    }
    & dotnet publish "$root\src\RemoteDebugger.Updater\RemoteDebugger.Updater.csproj" @options -p:NativeUpdateJob=true -o $job
    if ($LASTEXITCODE) { throw 'Update job build failed.' }
    $env:RD_UPDATER_JOB = Join-Path $payload 'RemoteDebugger.UpdateJob.exe'
    Copy-Item -LiteralPath "$job\RemoteDebugger.Updater.exe" -Destination $env:RD_UPDATER_JOB -Force
    $hashes = [ordered]@{ UpdateJob = Set-LocalTrialSignature $env:RD_UPDATER_JOB '1.2.0' }

    foreach ($component in 'Updater','Standby','Tray') {
        $crate = $component.ToLowerInvariant()
        $env:CARGO_TARGET_DIR = "$rust\$crate-target"
        & $cargo build --release --locked --manifest-path "$root\src\native\$crate\Cargo.toml"
        if ($LASTEXITCODE) { throw "Rust $component build failed." }
        $target = Join-Path $payload "RemoteDebugger.$component.exe"
        Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\rd-$crate.exe" -Destination $target -Force
        $expected = if ($component -eq 'Updater') { '1.2.0' } else { $version }
        $hashes[$component] = Set-LocalTrialSignature $target $expected
    }
    & dotnet publish "$root\src\RemoteDebugger\RemoteDebugger.csproj" @options -p:PublishReadyToRun=true -p:PublishReadyToRunComposite=false `
        "-p:Version=$version" -p:NativeStandby=true "-p:NativePayloadDir=$payload" "-p:UpdaterPayload=$payload\RemoteDebugger.Updater.exe" -o $release
    if ($LASTEXITCODE) { throw 'Local trial application build failed.' }
    $appHash = Set-LocalTrialSignature $app $version
    $probe = Start-Process -FilePath $app -ArgumentList '--check-standby' -WindowStyle Hidden -PassThru -Wait
    if ($probe.ExitCode -ne 0) { throw "Local trial embedded payload check failed with code $($probe.ExitCode)." }
    $commit = & git -C $root rev-parse HEAD
    if ($LASTEXITCODE) { throw 'Cannot identify the local build commit.' }
    $changes = & git -C $root status --porcelain
    if ($LASTEXITCODE) { throw 'Cannot check local changes.' }
    [ordered]@{
        version = $version; sourceCommit = $commit; sourceDirty = [bool]$changes
        updaterSha256 = $hashes.Updater; executableSha256 = $appHash
        localTrial = $true; payloadSha256 = $hashes
    } | ConvertTo-Json | Set-Content -LiteralPath "$release\build-info.json" -Encoding utf8

    if ($StageOnly) { return }
    $repair = & "$PSScriptRoot\Build-StandbyFirewall.ps1" -Trial $trial
    & $CompilerPath "/DAppVersion=$version" /DNativeStandby=1 "/DFirewallRepair=$repair" (Get-ControllerCredentialArgument) "/DReleaseDir=$release" "$root\installer\RemoteDebugger.iss"
    if ($LASTEXITCODE) { throw 'Local trial installer compilation failed.' }
    $setupHash = Set-LocalTrialSignature $setup $version
    [pscustomobject]@{ Installer = $setup; SHA256 = $setupHash; Version = $version; ExecutableSha256 = $appHash; PayloadSha256 = $hashes }
}
finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
}
