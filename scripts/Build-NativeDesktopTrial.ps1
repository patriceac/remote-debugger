#Requires -Version 7.0
# Stages a signed PC-PATRICE-only trial. No feed, setup, recovery sync or install.
[CmdletBinding()]
param([ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')][string]$StageName)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
if ([Environment]::MachineName -cne 'PC-PATRICE') { throw 'This build is limited to PC-PATRICE.' }
$root=Split-Path $PSScriptRoot
$rust=Join-Path $root 'artifacts\rust'
$stage=Join-Path $root 'artifacts\dogfood\0127'
if ($StageName) { $stage=Join-Path $stage $StageName }
$trial=Join-Path $stage 'native-desktop'
foreach ($directory in $stage,$trial,(Join-Path $stage 'standby')) {
    if ([IO.Directory]::CreateDirectory($directory).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected redirected stage.' }
}
$base=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'RemoteDebugger'
$paired=Join-Path $base 'RemoteDebugger.exe'
$installed=Get-Content -Raw -LiteralPath (Join-Path $base 'build-info.json') | ConvertFrom-Json
$pairedHash=(Get-FileHash -LiteralPath $paired).Hash
if (!$installed.localTrial -or $installed.version -cne '0.12.7' -or
    $pairedHash -cne $installed.executableSha256) { throw 'Expected the installed 0.12.7 trial.' }
$known=Get-AuthenticodeSignature -LiteralPath $paired
if (!$known.SignerCertificate -or $known.Status -eq 'HashMismatch') { throw 'The installed app signature is invalid.' }
$pin=$known.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
$cert=(Get-FileHash -LiteralPath (Join-Path $base 'RemoteDebugger.publisher.cer')).Hash
if ($pin -cne $cert) { throw 'Installed publisher differs from the enrolled certificate.' }
$native=Join-Path $trial 'RemoteDebugger.Desktop.exe'
$notice=Join-Path $trial 'RemoteDebugger.Notice.dll'
$framePrep=Join-Path $trial 'RemoteDebugger.FramePrep.dll'
if (Test-Path -LiteralPath "$trial\RemoteDebugger.Service.dll") {
    throw 'This stage contains a previous service DLL. Choose a new -StageName.'
}
$tray=Join-Path $trial 'RemoteDebugger.Tray.exe'
$codecs=Join-Path $trial 'codecs'
$ffmpeg=Join-Path $env:USERPROFILE '.nuget\packages\ffmpeg.gpl\20260918.1.0'
[void][IO.Directory]::CreateDirectory($codecs)
function Build-TrialComponent([string]$Name,[string]$Destination) {
    $manifest=Join-Path $root "src\native\$Name\Cargo.toml"
    & cargo.exe build --manifest-path $manifest --release --locked --offline
    if ($LASTEXITCODE) { throw "Cannot build $Name." }
    $image=if($Destination.EndsWith('.dll')){'rd_'+$Name.Replace('-','_')+'.dll'}else{"rd-$Name.exe"}
    Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\$image" -Destination $Destination -Force
    $version=(Get-Item -LiteralPath $Destination).VersionInfo
    if ($version.FileVersionRaw -ne [version]'0.12.7.0' -or
        $version.OriginalFilename -cne [IO.Path]::GetFileName($Destination)) { throw "Invalid $Name version metadata." }
    $proof=& "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $Destination -SkipRecovery
    if ($proof.PublisherSha256 -cne $pin -or $proof.Sha256 -cne (Get-FileHash -LiteralPath $Destination).Hash) {
        throw "Unexpected publisher or image for $Name."
    }
    return $proof.Sha256
}
$original=@{}
foreach ($key in 'PATH','CARGO_HOME','CARGO_TARGET_DIR','RUSTUP_HOME','RD_PUBLISHER_PIN','RD_NOTICE_SHA256','RD_FRAME_PREP_SHA256','RD_DESKTOP_SHA256') {
    $original[$key]=[Environment]::GetEnvironmentVariable($key)
}
try {
    $env:CARGO_HOME=Join-Path $rust 'cargo'
    $env:RUSTUP_HOME=Join-Path $rust 'rustup'
    $env:PATH="$env:CARGO_HOME\bin;$env:PATH"
    $env:CARGO_TARGET_DIR=Join-Path $rust 'desktop-target'
    $env:RD_PUBLISHER_PIN=$pin
    # Pin the exact signed dialog modules in the desktop before the tray pins it.
    $env:RD_NOTICE_SHA256=Build-TrialComponent 'notice' $notice
    $env:RD_FRAME_PREP_SHA256=Build-TrialComponent 'frame-prep' $framePrep
    $env:RD_DESKTOP_SHA256=Build-TrialComponent 'desktop' $native
    $trayHash=Build-TrialComponent 'tray' $tray
    $hashes=[ordered]@{'RemoteDebugger.Desktop.exe'=$env:RD_DESKTOP_SHA256;'RemoteDebugger.Tray.exe'=$trayHash}
    $hashes['RemoteDebugger.Notice.dll']=$env:RD_NOTICE_SHA256
    $hashes['RemoteDebugger.FramePrep.dll']=$env:RD_FRAME_PREP_SHA256
    $standbyHash=Build-TrialComponent 'standby' "$stage\standby\RemoteDebugger.Standby.exe"
    foreach($name in 'avcodec-63.dll','avutil-61.dll','swscale-10.dll','swresample-7.dll','LICENSE.txt'){
        $source=if ($name -eq 'LICENSE.txt') { "$ffmpeg\build\native\$name" } else { "$ffmpeg\runtimes\win-x64\native\$name" }
        $dest=Join-Path $codecs $name
        $digest=(Get-FileHash -LiteralPath $source).Hash
        if (!(Test-Path -LiteralPath $dest -PathType Leaf) -or (Get-FileHash -LiteralPath $dest).Hash -cne $digest){
            Copy-Item -LiteralPath $source -Destination $dest -Force
        }
        $hashes["codecs\$name"]=$digest
    }
    # The release binary checks both Authenticode signatures and all four
    # built-in codec pins, then actually creates the H.264 decoder.
    $verify=Start-Process -FilePath $native -ArgumentList 'cli','verify-native-trial' -WindowStyle Hidden -Wait -PassThru
    if ($verify.ExitCode -ne 0) { throw 'Desktop, tray, dialog modules or codec verification failed.' }
    $proof=[ordered]@{computer=[Environment]::MachineName;version=$installed.version;localTrial=$true;publisher=$pin;pairedSha256=$pairedHash;files=$hashes}
    $proof | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath "$trial\trial.json" -Encoding utf8NoBOM
    [pscustomobject]@{Directory=$trial;Version=$installed.version;NativeBytes=(Get-Item -LiteralPath $native).Length;TrayBytes=(Get-Item -LiteralPath $tray).Length;Standby=$standbyHash;Verified=$true}
} finally {
    foreach ($key in $original.Keys) {[Environment]::SetEnvironmentVariable($key,$original[$key])}
}
