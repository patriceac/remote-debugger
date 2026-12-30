#Requires -Version 7.0
# StageOnly. Reuse verified PC-PATRICE inputs without modifying the original trial.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ([Environment]::MachineName -cne 'PC-PATRICE') { throw 'Only PC-PATRICE can stage this trial.' }
$root = Split-Path $PSScriptRoot
$trial = Join-Path $root 'artifacts\dogfood\0127'
$guarded = Join-Path $trial 'guarded'
$payload = Join-Path $guarded 'payload'
$release = Join-Path $guarded 'release'
$app = Join-Path $release 'RemoteDebugger.exe'
$native = Join-Path $trial 'native-desktop'
$install = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'RemoteDebugger'
$info = Get-Content -LiteralPath "$install\build-info.json" -Raw | ConvertFrom-Json
$manifestHash = (Get-FileHash -LiteralPath "$native\trial.json").Hash
$desktop = Get-Content -LiteralPath "$native\trial.json" -Raw | ConvertFrom-Json
$pair = Get-Content -LiteralPath "$trial\native-updater\validation.json" -Raw | ConvertFrom-Json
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
$updater = Join-Path "$trial\native-updater" $pair.directory
$probe = Join-Path $root 'artifacts\rust\native-updater-trial-target\verify-trial.exe'
if (!(Test-Path -LiteralPath $probe -PathType Leaf)) { throw 'Stage the updater with Build-NativeUpdaterTrial.ps1 first.' }

function Assert-TrialImage([string]$Path, [string]$Hash, [string]$Role) {
    # Use the same offline Authenticode validation as the updater, including
    # CMS and PE hashing for the private publisher with no public trust root.
    $kind = if ($Role -eq 'Host') { 'app' } else { 'sidecar' }
    $digest = & $probe $Path $pin $kind
    if ($LASTEXITCODE -or $Hash -cnotmatch '^[0-9A-F]{64}$' -or $digest -cne $Hash) {
        throw "Signature or file digest mismatch for $Path"
    }
    if ($kind -eq 'app') { return }
    $v = (Get-Item -LiteralPath $Path).VersionInfo
    $isUpdater = $Role -in 'UpdateJob','Updater'
    $expectedName = if ($isUpdater) { 'RemoteDebugger.Updater.dll' } else { "RemoteDebugger.$Role.exe" }
    $product = if ($isUpdater) { 'RemoteDebugger.Updater' } elseif ($Role -eq 'Desktop') { 'RemoteDebugger' } else { 'Remote Debugger' }
    $number = if ($isUpdater) { [version]'1.2.0.0' } else { [version]'0.12.7.0' }
    if ($v.OriginalFilename -cne $expectedName -or $v.FileVersionRaw -ne $number -or $v.ProductName -cne $product) {
        throw "Unexpected metadata for $Role"
    }
}
function Test-EmbeddedPin([string]$Path, [string]$Hash) {
    [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Path)).Contains($Hash, [StringComparison]::Ordinal)
}

Assert-TrialImage "$install\RemoteDebugger.exe" $info.executableSha256 Host
Assert-TrialImage "$install\Support\RemoteDebugger.Support.exe" $info.executableSha256 Host
$desktopHash = $desktop.files.'RemoteDebugger.Desktop.exe'
Assert-TrialImage "$native\RemoteDebugger.Desktop.exe" $desktopHash Desktop
foreach ($name in 'avcodec-63.dll','avutil-61.dll','swscale-10.dll','swresample-7.dll','LICENSE.txt') {
    $file = "codecs\$name"
    if ((Get-FileHash -LiteralPath "$native\$file").Hash -cne $desktop.files.$file) { throw "Desktop codec mismatch for $name" }
}
$hashes = [ordered]@{
    UpdateJob = $pair.staged.job.sha256; Updater = $pair.staged.scheduler.sha256
    Standby = $info.payloadSha256.Standby; Tray = $desktop.files.'RemoteDebugger.Tray.exe'
}
$source = @{ Updater = $updater; UpdateJob = $updater; Standby = "$trial\payload"; Tray = $native }
foreach ($path in $guarded,$payload,$release,"$guarded\build") {
    $dir = [IO.Directory]::CreateDirectory($path)
    if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected redirected staging directory $path" }
}
$locks = [Collections.Generic.List[IO.FileStream]]::new()
$telemetry = $env:DOTNET_CLI_TELEMETRY_OPTOUT
$workload = $env:DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE
try {
    $locks.Add([IO.File]::OpenRead("$native\trial.json"))
    if ((Get-FileHash -LiteralPath "$native\trial.json").Hash -cne $manifestHash) { throw 'Desktop manifest changed.' }
    foreach ($file in 'RemoteDebugger.Desktop.exe','codecs\avcodec-63.dll','codecs\avutil-61.dll','codecs\swscale-10.dll','codecs\swresample-7.dll','codecs\LICENSE.txt') {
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

    $env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
    $env:DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE = '1'
    $cache = Join-Path ([Environment]::GetFolderPath('UserProfile')) '.nuget\packages'
    $options = @('-c','Release','-r','win-x64','--self-contained','true',
        '--artifacts-path',"$guarded\build",'--disable-build-servers',"-p:RestoreSources=$cache",'-p:NuGetAudit=false',
        '-p:PublishSingleFile=true','-p:IncludeNativeLibrariesForSelfExtract=true','-p:DebugType=none',
        '-p:PublishReadyToRun=true','-p:PublishReadyToRunComposite=false',"-p:Version=$version",
        '-p:NativeStandby=true',"-p:NativeDesktopDir=$native","-p:NativePayloadDir=$payload","-p:UpdaterPayload=$payload\RemoteDebugger.Updater.exe")
    & dotnet publish "$root\src\RemoteDebugger\RemoteDebugger.csproj" @options -o $release
    if ($LASTEXITCODE) { throw 'Guarded host build failed.' }
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $app -SkipRecovery
    if ($signed.PublisherSha256 -cne $pin -or (Get-FileHash -LiteralPath $signed.PublicCertificate).Hash -cne $pin) {
        throw 'Host signing identity changed.'
    }
    $locks.Add([IO.File]::OpenRead($app))
    Assert-TrialImage $app $signed.Sha256 Host
    $check = Start-Process -FilePath $app -ArgumentList '--check-standby' -WindowStyle Hidden -PassThru -Wait
    if ($check.ExitCode) { throw "Guarded embedded payload preflight failed with code $($check.ExitCode)." }
    Assert-TrialImage "$native\RemoteDebugger.Desktop.exe" $desktopHash Desktop
    $commit = & git -C $root rev-parse HEAD
    if ($LASTEXITCODE) { throw 'Cannot identify the local build commit.' }
    $changes = & git -C $root status --porcelain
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
    $env:DOTNET_CLI_TELEMETRY_OPTOUT = $telemetry
    $env:DOTNET_CLI_WORKLOAD_UPDATE_NOTIFY_DISABLE = $workload
}
