#Requires -Version 7.0
# Assemble the one-PC trial only after both native stages and the guarded
# Windows host have passed their independent offline preflight checks.
[CmdletBinding()]
param([string]$CompilerPath,[ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9_-]*$')][string]$StageName)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
if ([Environment]::MachineName -cne 'PC-PATRICE'){throw 'Only PC-PATRICE can package this trial.'}
$root=Split-Path $PSScriptRoot
$trial=Join-Path $root 'artifacts\dogfood\0127'
if ($StageName) { $trial=Join-Path $trial $StageName }
$guarded=Join-Path $trial 'guarded'
$stage=Join-Path $trial 'native-desktop'
$probe=& "$PSScriptRoot\Build-TrialVerifier.ps1"
if (!$CompilerPath){
    $CompilerPath=@(
        (Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
        (Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Inno Setup 6\ISCC.exe')
        "$root\..\Tools\InnoSetup\7.0.2\tools\ISCC.exe"
    ) | Where-Object {$_ -and (Test-Path -LiteralPath $_ -PathType Leaf)} | Select-Object -First 1
}
if (!$CompilerPath){throw 'Inno Setup compiler not found.'}
$locks=[Collections.Generic.List[IO.FileStream]]::new()
try {
    # Keep the compiler inputs and both executable checks bound to the same files.
    foreach ($path in "$guarded\release\RemoteDebugger.exe","$guarded\release\build-info.json",
        "$guarded\release\RemoteDebugger.publisher.cer","$guarded\payload\RemoteDebugger.Standby.exe",
        "$stage\RemoteDebugger.Desktop.exe","$stage\RemoteDebugger.Notice.dll",
        "$stage\RemoteDebugger.FramePrep.dll","$stage\trial.json") {
        $locks.Add([IO.File]::OpenRead($path))
    }
    $result=if ($StageName){& $probe guarded $StageName}else{& $probe guarded}
    if ($LASTEXITCODE -or !$result) {throw 'Guarded image and manifest verification failed.'}
    $info=$result | ConvertFrom-Json
    $pin=$info.publisher
    foreach ($item in @(@("$stage\RemoteDebugger.Desktop.exe",'cli verify-native-trial'),@("$guarded\release\RemoteDebugger.exe",'--check-standby'))){
        $check=Start-Process -FilePath $item[0] -ArgumentList $item[1] -PassThru -WindowStyle Hidden -Wait
        if ($check.ExitCode -eq 9 -and $item[1] -eq '--check-standby'){throw 'Close Remote Debugger on PC-PATRICE before refreshing or restoring the trial.'}
        if ($check.ExitCode -ne 0){throw "Native trial check failed ($($check.ExitCode))."}
    }
    . "$PSScriptRoot\ControllerCredential.ps1"
    $credential=Get-ControllerCredentialArgument
    $version=$info.version
    $setup="$guarded\installer\RemoteDebugger-$version-Local-Trial-Setup.exe"
    & $CompilerPath /Qp "/DAppVersion=$version" /DNativeStandby=1 "/DNativeDesktopDir=$stage" $credential "/DReleaseDir=$guarded\release" "$root\installer\RemoteDebugger.iss"
    if ($LASTEXITCODE){throw 'Inno Setup compilation failed.'}
} finally {
    foreach ($file in $locks) { $file.Dispose() }
}
$proof=& "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $setup -SkipRecovery
if ($proof.PublisherSha256 -cne $pin -or $proof.Sha256 -cne (Get-FileHash -LiteralPath $setup).Hash) {
    throw 'The installer signature does not match the enrolled publisher.'
}
[pscustomobject]@{Installer=$setup;Version=$version;Sha256=$proof.Sha256;Desktop=$info.desktopSha256;LocalTrial=$true}
