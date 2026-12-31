#Requires -Version 7.0
# StageOnly. Reuse verified PC-PATRICE inputs without modifying the original trial.
[CmdletBinding()]
param([ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')][string]$StageName)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ([Environment]::MachineName -cne 'PC-PATRICE') { throw 'Only PC-PATRICE can stage this trial.' }
$root = Split-Path $PSScriptRoot
$trial = Join-Path $root 'artifacts\dogfood\0127'
$stage = if ($StageName) { Join-Path $trial $StageName } else { $trial }
if ((Get-Item -LiteralPath $stage).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected redirected stage.' }
$guarded = Join-Path $stage 'guarded'
$payload = Join-Path $guarded 'payload'
$release = Join-Path $guarded 'release'
$app = Join-Path $release 'RemoteDebugger.exe'
$native = Join-Path $stage 'native-desktop'
$install = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'RemoteDebugger'
$info = Get-Content -LiteralPath "$install\build-info.json" -Raw | ConvertFrom-Json
$manifestHash = (Get-FileHash -LiteralPath "$native\trial.json").Hash
$desktop = Get-Content -LiteralPath "$native\trial.json" -Raw | ConvertFrom-Json
$pair = Get-Content -LiteralPath "$stage\native-updater\validation.json" -Raw | ConvertFrom-Json
$pin = (Get-FileHash -LiteralPath "$install\RemoteDebugger.publisher.cer").Hash
$version = '0.12.7'
if ($pin -cne '772169E21DEBE5D4E39D74BE04F168038C539552844CA06F86766A5FAEAD36EC' -or
    $info.version -cne $version -or $desktop.version -cne $version -or
    $desktop.computer -cne 'PC-PATRICE' -or $pair.computer -cne 'PC-PATRICE' -or
    !$info.localTrial -or !$desktop.localTrial -or !$pair.localTrial -or !$pair.stagedOnly -or
    $pair.directory -cnotmatch '^pair-[0-9a-f]{32}$' -or $pair.publisherSha256 -cne $pin -or
    $desktop.publisher -cne $pin -or $pair.installed.app.sha256 -cne $info.executableSha256 -or
    $pair.installed.scheduler.sha256 -cne $info.updaterSha256 -or
    $pair.installed.job.sha256 -cne $info.payloadSha256.UpdateJob -or
    $pair.staged.embeddedJobSha256 -cne $pair.staged.job.sha256) {
    throw 'The installed trial, native desktop or staged updater pair does not match PC-PATRICE.'
}
$updater = Join-Path "$stage\native-updater" $pair.directory
$probe = & "$PSScriptRoot\Build-TrialVerifier.ps1"

function Assert-TrialImage([string]$Path, [string]$Hash, [string]$Role) {
    # Use the same offline Authenticode validation as the updater, including
    # CMS and PE hashing for the private publisher with no public trust root.
    $digest = & $probe image $Role $Path
    if ($LASTEXITCODE -or $Hash -cnotmatch '^[0-9A-F]{64}$' -or $digest -cne $Hash) {
        throw "Signature or file digest mismatch for $Path"
    }
}
function Test-EmbeddedPin([string]$Path, [string]$Hash) {
    [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Path)).Contains($Hash, [StringComparison]::Ordinal)
}

Assert-TrialImage "$install\RemoteDebugger.exe" $info.executableSha256 Host
Assert-TrialImage "$install\Support\RemoteDebugger.Support.exe" $info.executableSha256 Host
$desktopHash = $desktop.files.'RemoteDebugger.Desktop.exe'
Assert-TrialImage "$native\RemoteDebugger.Desktop.exe" $desktopHash Desktop
$noticeHash = $desktop.files.'RemoteDebugger.Notice.dll'
Assert-TrialImage "$native\RemoteDebugger.Notice.dll" $noticeHash Notice
$frameHash = $desktop.files.'RemoteDebugger.FramePrep.dll'
Assert-TrialImage "$native\RemoteDebugger.FramePrep.dll" $frameHash FramePrep
if ($desktop.files.PSObject.Properties['RemoteDebugger.Service.dll'] -or (Test-Path -LiteralPath "$native\RemoteDebugger.Service.dll")) {
    throw 'The desktop stage predates the statically linked service. Rebuild under a new -StageName.'
}
foreach ($name in 'avcodec-63.dll','avutil-61.dll','swscale-10.dll','swresample-7.dll','LICENSE.txt') {
    $file = "codecs\$name"
    if ((Get-FileHash -LiteralPath "$native\$file").Hash -cne $desktop.files.$file) { throw "Desktop codec mismatch for $name" }
}
$hashes = [ordered]@{
    UpdateJob = $pair.staged.job.sha256; Updater = $pair.staged.scheduler.sha256
    Standby = (Get-FileHash -LiteralPath "$stage\standby\RemoteDebugger.Standby.exe").Hash
    Tray = $desktop.files.'RemoteDebugger.Tray.exe'
}
$source = @{ Updater = $updater; UpdateJob = $updater; Standby = "$stage\standby"; Tray = $native }
foreach ($path in $guarded,$payload,$release) {
    $dir = [IO.Directory]::CreateDirectory($path)
    if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected redirected staging directory $path" }
}
$locks = [Collections.Generic.List[IO.FileStream]]::new()
$original = @{}
foreach ($key in 'PATH','CARGO_HOME','CARGO_TARGET_DIR','RUSTUP_HOME','RD_PUBLISHER_PIN','RD_NOTICE_SHA256',
    'RD_FRAME_PREP_SHA256','RD_DESKTOP_SHA256','RD_NATIVE_DIR','RD_PAYLOAD_DIR','RD_SOURCE_COMMIT') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    $locks.Add([IO.File]::OpenRead("$native\trial.json"))
    if ((Get-FileHash -LiteralPath "$native\trial.json").Hash -cne $manifestHash) { throw 'Desktop manifest changed.' }
    foreach ($file in 'RemoteDebugger.Desktop.exe','RemoteDebugger.Notice.dll','RemoteDebugger.FramePrep.dll','codecs\avcodec-63.dll','codecs\avutil-61.dll','codecs\swscale-10.dll','codecs\swresample-7.dll','codecs\LICENSE.txt') {
        $locks.Add([IO.File]::OpenRead("$native\$file"))
        if ((Get-FileHash -LiteralPath "$native\$file").Hash -cne $desktop.files.$file) { throw "Desktop stage changed for $file" }
    }
    foreach ($role in $hashes.Keys) {
        $name = "RemoteDebugger.$role.exe"
        $dest = Join-Path $payload $name
        $tmp = Join-Path $payload ([IO.Path]::GetRandomFileName())
        [IO.File]::Copy((Join-Path $source[$role] $name), $tmp)
        [IO.File]::Move($tmp, $dest, $true)
        $locks.Add([IO.File]::OpenRead($dest))
        Assert-TrialImage $dest $hashes[$role] $role
    }
    if (!(Test-EmbeddedPin "$payload\RemoteDebugger.Tray.exe" $desktopHash) -or
        !(Test-EmbeddedPin "$payload\RemoteDebugger.Updater.exe" $hashes.UpdateJob)) {
        throw 'Staged tray or scheduler does not pin its intended companion.'
    }

    $commit = & git -C $root rev-parse HEAD
    if ($LASTEXITCODE) { throw 'Cannot identify the local build commit.' }
    $env:CARGO_HOME = "$root\artifacts\rust\cargo"
    $env:RUSTUP_HOME = "$root\artifacts\rust\rustup"
    $env:CARGO_TARGET_DIR = "$root\artifacts\rust\native-host-target"
    $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    $env:RD_SOURCE_COMMIT = $commit
    $env:RD_PUBLISHER_PIN = $pin
    $env:RD_NOTICE_SHA256 = $noticeHash
    $env:RD_FRAME_PREP_SHA256 = $frameHash
    $env:RD_DESKTOP_SHA256 = $desktopHash
    $env:RD_NATIVE_DIR = $native
    $env:RD_PAYLOAD_DIR = $payload
    & cargo.exe build --manifest-path "$root\src\native\windows-host\Cargo.toml" --features packaged --release --locked --offline
    if ($LASTEXITCODE) { throw 'Rust application build failed.' }
    $image = "$env:CARGO_TARGET_DIR\release\rd-windows-host.exe"
    $tmp = Join-Path $release ([IO.Path]::GetRandomFileName())
    [IO.File]::Copy($image, $tmp)
    [IO.File]::Move($tmp, $app, $true)
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $app -SkipRecovery
    if ($signed.PublisherSha256 -cne $pin -or (Get-FileHash -LiteralPath $signed.PublicCertificate).Hash -cne $pin) {
        throw 'Host signing identity changed.'
    }
    $locks.Add([IO.File]::OpenRead($app))
    Assert-TrialImage $app $signed.Sha256 Host
    $check = Start-Process -FilePath $app -ArgumentList '--check-standby' -WindowStyle Hidden -PassThru -Wait
    if ($check.ExitCode) { throw "Guarded embedded payload preflight failed with code $($check.ExitCode)." }
    Assert-TrialImage "$native\RemoteDebugger.Desktop.exe" $desktopHash Desktop
    Assert-TrialImage "$native\RemoteDebugger.Notice.dll" $noticeHash Notice
    Assert-TrialImage "$native\RemoteDebugger.FramePrep.dll" $frameHash FramePrep
    if ((& git -C $root rev-parse HEAD) -cne $commit) { throw 'Source revision changed during the build.' }
    $changes = & git -C $root status --porcelain -- src/native scripts installer
    if ($LASTEXITCODE) { throw 'Cannot check local changes.' }
    $metadata = [ordered]@{
        version = $version; sourceCommit = $commit; sourceDirty = [bool]$changes
        updaterSha256 = $hashes.Updater; executableSha256 = $signed.Sha256; desktopSha256 = $desktopHash
        localTrial = $true; payloadSha256 = $hashes
    }
    $tmp = Join-Path $release ([IO.Path]::GetRandomFileName())
    $metadata | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $tmp -Encoding utf8NoBOM
    [IO.File]::Move($tmp, "$release\build-info.json", $true)
    if (Test-EmbeddedPin "$native\RemoteDebugger.Desktop.exe" $info.executableSha256) {
        Write-Warning 'This desktop still pins the previous signed host. Rebuild the desktop and restage before deployment.'
    }
    [pscustomobject]@{ Stage = $release; Version = $version; Host = $signed.Sha256; Desktop = $desktopHash; Preflight = $check.ExitCode }
} finally {
    foreach ($file in $locks) { $file.Dispose() }
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
}
