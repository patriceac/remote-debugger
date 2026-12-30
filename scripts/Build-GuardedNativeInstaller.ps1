#Requires -Version 7.0
# Assemble the one-PC trial only after both native stages and the guarded
# Windows host have passed their independent offline preflight checks.
[CmdletBinding()]
param([string]$CompilerPath)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
if ([Environment]::MachineName -cne 'PC-PATRICE'){throw 'Only PC-PATRICE can package this trial.'}
$root=Split-Path $PSScriptRoot
$trial=Join-Path $root 'artifacts\dogfood\0127'
$guarded=Join-Path $trial 'guarded'
$stage=Join-Path $trial 'native-desktop'
$base=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'RemoteDebugger'
$info=Get-Content -LiteralPath "$guarded\release\build-info.json" -Raw | ConvertFrom-Json
$native=Get-Content -LiteralPath "$stage\trial.json" -Raw | ConvertFrom-Json
$pin=(Get-FileHash -LiteralPath "$base\RemoteDebugger.publisher.cer").Hash
if ($native.computer -cne 'PC-PATRICE' -or $native.publisher -cne $pin -or !$info.localTrial -or !$native.localTrial -or
    $info.version -cne '0.12.7' -or $native.version -cne $info.version -or
    $info.desktopSha256 -cne $native.files.'RemoteDebugger.Desktop.exe' -or
    $info.payloadSha256.Tray -cne $native.files.'RemoteDebugger.Tray.exe' -or
    $info.executableSha256 -cne (Get-FileHash -LiteralPath "$guarded\release\RemoteDebugger.exe").Hash -or
    $native.pairedSha256 -cne (Get-FileHash -LiteralPath "$base\RemoteDebugger.exe").Hash) {
    throw 'The verified desktop and guarded host stages do not match the installation.'
}
foreach ($entry in $native.files.PSObject.Properties){
    if ($entry.Name -notmatch '^(RemoteDebugger\.(Tray|Desktop)\.exe|codecs\\(avcodec-63\.dll|avutil-61\.dll|swresample-7\.dll|swscale-10\.dll|LICENSE\.txt))$' -or
        $entry.Value -cne (Get-FileHash -LiteralPath (Join-Path $stage $entry.Name)).Hash) {throw 'Native stage changed.'}
}
foreach ($item in @(@("$stage\RemoteDebugger.Desktop.exe",'cli verify-native-trial'),@("$guarded\release\RemoteDebugger.exe",'--check-standby'))){
    $check=Start-Process -FilePath $item[0] -ArgumentList $item[1] -PassThru -WindowStyle Hidden -Wait
    if ($check.ExitCode -eq 9 -and $item[1] -eq '--check-standby'){throw 'Close Remote Debugger on PC-PATRICE before refreshing or restoring the trial.'}
    if ($check.ExitCode -ne 0){throw "Native trial check failed ($($check.ExitCode))."}
}
if (!$CompilerPath){
    $CompilerPath=@(
        (Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
        (Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Inno Setup 6\ISCC.exe')
        "$root\..\Tools\InnoSetup\7.0.2\tools\ISCC.exe"
    ) | Where-Object {$_ -and (Test-Path -LiteralPath $_ -PathType Leaf)} | Select-Object -First 1
}
if (!$CompilerPath){throw 'Inno Setup compiler not found.'}
. "$PSScriptRoot\ControllerCredential.ps1"
$repair=& "$PSScriptRoot\Build-StandbyFirewall.ps1" -Trial $guarded
$credential=Get-ControllerCredentialArgument
$version=$info.version
$setup="$guarded\installer\RemoteDebugger-$version-Local-Trial-Setup.exe"
& $CompilerPath /Qp "/DAppVersion=$version" /DNativeStandby=1 "/DNativeDesktopDir=$stage" "/DFirewallRepair=$repair" $credential "/DReleaseDir=$guarded\release" "$root\installer\RemoteDebugger.iss"
if ($LASTEXITCODE){throw 'Inno Setup compilation failed.'}
$proof=& "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $setup -SkipRecovery
if ($proof.PublisherSha256 -cne $pin -or $proof.Sha256 -cne (Get-FileHash -LiteralPath $setup).Hash) {
    throw 'The installer signature does not match the enrolled publisher.'
}
[pscustomobject]@{Installer=$setup;Version=$version;Sha256=$proof.Sha256;Desktop=$info.desktopSha256;LocalTrial=$true}
