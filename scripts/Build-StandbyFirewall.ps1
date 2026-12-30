#Requires -Version 7.0
param([Parameter(Mandatory)][string]$Trial)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$image = Join-Path $Trial 'payload\RemoteDebugger.Standby.exe'
$hash = (Get-FileHash -LiteralPath $image).Hash
$info = Get-Content -Raw -LiteralPath "$Trial\release\build-info.json" | ConvertFrom-Json
if (!$info.localTrial -or $info.payloadSha256.Standby -cne $hash) { throw 'Standby payload mismatch.' }
$pin = Join-Path $Trial 'TrialImage.cs'
"internal static class TrialImage { internal const string Sha256 = ""$hash""; }" | Set-Content -LiteralPath $pin
$helper = Join-Path $Trial 'RemoteDebugger-LAN-Repair.exe'
$options = @('/nologo','/target:winexe','/platform:x64','/optimize+','/define:FIREWALL_HELPER',
    "/win32manifest:$root\installer\StandbyFirewall.manifest", "/win32icon:$root\src\RemoteDebugger\Assets\RemoteDebugger.ico")
& "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" @options "/out:$helper" "$root\installer\StandbyFirewall.cs" $pin
if ($LASTEXITCODE) { throw 'LAN repair helper compilation failed.' }
$signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $helper -SkipRecovery
$publisher = (Get-AuthenticodeSignature -LiteralPath $image).SignerCertificate
if ($signed.PublisherSha256 -cne $publisher.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)) {
    throw 'LAN repair helper publisher mismatch.'
}
$helper
