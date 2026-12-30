#Requires -Version 7.0
param(
    [string]$CompilerPath,
    [switch]$Sign,
    [string]$InternetProfilePath,
    [switch]$WithoutInternetProfile,
    [switch]$ControllerOnly,
    [switch]$Install,
    [switch]$Unattended
)
$ErrorActionPreference = 'Stop'
if ($Unattended -and -not $Install) { throw 'Unattended requires -Install.' }
if ($ControllerOnly -and ($Unattended -or $WithoutInternetProfile)) { throw 'Controller setup is interactive and private.' }
. (Join-Path $PSScriptRoot 'ControllerCredential.ps1')
. (Join-Path $PSScriptRoot 'InstallerArguments.ps1')
$projectRoot = Split-Path $PSScriptRoot
$releaseExecutable = Join-Path $projectRoot 'artifacts\release\RemoteDebugger.exe'
$definition = Join-Path $projectRoot 'installer\RemoteDebugger.iss'
$outputDirectory = Join-Path $projectRoot 'artifacts\installer'

if (!(Test-Path -LiteralPath $releaseExecutable -PathType Leaf)) {
    throw 'Build the signed Release executable before building the installer.'
}
$payloadSignature = Get-AuthenticodeSignature -LiteralPath $releaseExecutable
if ($null -eq $payloadSignature.SignerCertificate -or $payloadSignature.Status -eq 'HashMismatch') {
    throw 'The Release executable must have a valid Authenticode signature before it can be packaged.'
}

if ([string]::IsNullOrWhiteSpace($CompilerPath)) {
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($null -ne $command) { $CompilerPath = $command.Source }
}
if ([string]::IsNullOrWhiteSpace($CompilerPath)) {
    $compilerCandidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $projectRoot '..\Tools\InnoSetup\7.0.2\tools\ISCC.exe')
    )
    $installed = $compilerCandidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if ($null -ne $installed) { $CompilerPath = $installed }
}
if ([string]::IsNullOrWhiteSpace($CompilerPath) -or !(Test-Path -LiteralPath $CompilerPath -PathType Leaf)) {
    throw 'Inno Setup compiler not found. Install Inno Setup or pass -CompilerPath.'
}

[xml]$buildProperties = Get-Content -LiteralPath (Join-Path $projectRoot 'Directory.Build.props') -Raw
$version = [string]$buildProperties.Project.PropertyGroup.Version
if ([string]::IsNullOrWhiteSpace($version)) { throw 'Directory.Build.props does not define Version.' }
& "$PSScriptRoot\Assert-ReleaseVersion.ps1"

$compilerArguments = @('/DAppVersion=' + $version)
if (-not $WithoutInternetProfile) { $compilerArguments += Get-ControllerCredentialArgument }
if ($ControllerOnly) {
    $definition = Join-Path $projectRoot 'installer\ControllerSetup.iss'
} elseif (-not $WithoutInternetProfile) {
    if (!$InternetProfilePath) {
        $InternetProfilePath = Join-Path $projectRoot 'artifacts\release\RemoteDebugger-Network.rdrelay'
        & $releaseExecutable cli network-profile --file $InternetProfilePath | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'The local administrator could not sign the public network profile.' }
    }
    $profileFile = Get-Item -LiteralPath $InternetProfilePath -ErrorAction Stop
    if ($profileFile.PSIsContainer -or $profileFile.Length -gt 16384) { throw 'Invalid internet setup file.' }
    try { $profile = Get-Content -LiteralPath $profileFile.FullName -Raw | ConvertFrom-Json -ErrorAction Stop }
    catch { throw 'Invalid internet setup JSON.' }
    if ($profile.format -cne 'RemoteDebugger.Network.v1' -or
        [string]$profile.securityId -cnotmatch '^[a-f0-9]{32}$' -or
        [string]$profile.groupId -cnotmatch '^[A-F0-9]{64}$' -or
        [string]$profile.relayUrl -cnotmatch '^https://[a-zA-Z0-9.:-]+/?$' -or
        [string]$profile.signature -cnotmatch '^[a-zA-Z0-9+/]{86}==$' -or
        @($profile.psobject.Properties.Name | Where-Object { $_ -cnotin @('format','securityId','groupId','relayUrl','signature') }).Count) {
        throw 'Only a signed, public network profile may be packaged.'
    }
    $compilerArguments += '/DRelayProfilePath=' + $profileFile.FullName
}

New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
& $CompilerPath @compilerArguments $definition
if ($LASTEXITCODE -ne 0) { throw 'Installer compilation failed.' }

$suffix = if ($ControllerOnly) { '-Controller-Setup.exe' } elseif ($WithoutInternetProfile) { '-Setup.exe' } else { '-Private-Setup.exe' }
$installer = Join-Path $outputDirectory ('RemoteDebugger-' + $version + $suffix)
if (!(Test-Path -LiteralPath $installer -PathType Leaf)) { throw 'The installer compiler did not produce the expected file.' }
if ($Sign) {
    & (Join-Path $PSScriptRoot 'Sign-Release.ps1') -ExecutablePath $installer
    & "$PSScriptRoot\Assert-ReleaseVersion.ps1" -InstallerPath $installer
}

$signature = Get-AuthenticodeSignature -LiteralPath $installer
[pscustomobject]@{
    Installer = $installer
    Bytes = (Get-Item -LiteralPath $installer).Length
    SHA256 = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash
    SignatureStatus = $signature.Status.ToString()
    Signed = $null -ne $signature.SignerCertificate -and $signature.Status -ne 'HashMismatch'
    InternetPreconfigured = -not ($WithoutInternetProfile -or $ControllerOnly)
} | ConvertTo-Json

if ($Install) {
    $launch = @{ FilePath = $installer; PassThru = $true }
    $installArguments = @(Get-InstallerArguments -Unattended:$Unattended)
    if ($installArguments.Count) { $launch.ArgumentList = $installArguments; $launch.WindowStyle = 'Hidden' }
    $setup = Start-Process @launch
    $setup.WaitForExit()
    if ($setup.ExitCode -ne 0) { throw "Installer failed with exit code $($setup.ExitCode)." }
    [pscustomobject]@{ Installed = $true; Unattended = [bool]$Unattended; ExitCode = $setup.ExitCode } | ConvertTo-Json
}

# Only retire older signed builds of this installer variant after success.
if ($Sign -and $signature.SignerCertificate -and $signature.Status -ne 'HashMismatch') {
    foreach ($old in Get-ChildItem -LiteralPath $outputDirectory -File -Filter "RemoteDebugger-*$suffix") {
        if ($old.LinkType -or $old.Name -notmatch ('^RemoteDebugger-(\d+\.\d+\.\d+)' + [regex]::Escape($suffix) + '$') -or
            [version]$Matches[1] -ge [version]$version) { continue }
        $signed = Get-AuthenticodeSignature -LiteralPath $old.FullName
        if ($signed.SignerCertificate.Thumbprint -eq $signature.SignerCertificate.Thumbprint -and $signed.Status -ne 'HashMismatch') {
            Remove-Item -LiteralPath $old.FullName
        }
    }
}
