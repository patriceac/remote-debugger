#Requires -Version 7.4
# Stages only public signed payloads in the private Worker assets. Never deploys or signs.
param(
    [string]$ReleaseFolder = (Join-Path $PSScriptRoot '..\..\Games\SolitaireCollection\Release'),
    [string]$Launcher,
    [string]$AssetRoot = (Join-Path $PSScriptRoot '..\relay\android-release'),
    [switch]$VerifyOnly
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$pin = '8B2FC588CD2677573D05D5DD59408D25DD1587232559FED51C5C1FFBB5557FB0'
$algorithm = [Security.Cryptography.HashAlgorithmName]::SHA256
$AssetRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($AssetRoot)
$ReleaseFolder = (Get-Item -LiteralPath $ReleaseFolder).FullName
if (!$Launcher) { $Launcher = Join-Path $ReleaseFolder '..\obj\SignedSetup\Launcher\SolitaireCollection.exe' }

function Read-SolitaireCatalog([byte[]]$Bytes) {
    if ($Bytes.Length -gt 16384) { throw 'Oversized software catalog.' }
    $json = [Text.Json.JsonDocument]::Parse([ReadOnlyMemory[byte]]$Bytes)
    $m = @{}
    try {
        foreach ($field in $json.RootElement.EnumerateObject()) {
            if ($field.Name -cnotin 'product','version','sha256','size','gameSha256','launcherSha256','certificate','signature' -or
                $m.ContainsKey($field.Name)) { throw 'Unexpected or duplicate software catalog field.' }
            $m[$field.Name] = if ($field.Name -ceq 'size') { $field.Value.GetInt64() } else { $field.Value.GetString() }
        }
    } finally { $json.Dispose() }
    if ($m.Count -ne 8 -or $m.product -cne 'solitaire-collection' -or
        $m.version -cnotmatch '\A(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}\z' -or
        [version]$m.version -lt [version]'1.4.0' -or $m.size -lt 1 -or $m.size -gt 512MB) {
        throw 'Invalid Solitaire Collection release metadata.'
    }
    foreach ($hash in $m.sha256,$m.gameSha256,$m.launcherSha256) {
        if ($hash -cnotmatch '\A[A-F0-9]{64}\z') { throw 'Invalid software SHA-256.' }
    }
    $der = [Convert]::FromBase64String($m.certificate)
    if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($der)) -cne $pin) { throw 'Unexpected Solitaire publisher.' }
    $cert = [Security.Cryptography.X509Certificates.X509Certificate2]::new($der)
    $key = $null
    try {
        $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPublicKey($cert)
        $canonical = 'RemoteDebugger.Software.v1', $m.product, $m.version, $m.sha256,
            $m.size.ToString([Globalization.CultureInfo]::InvariantCulture), $m.gameSha256, $m.launcherSha256 -join '|'
        if (!$key.VerifyData([Text.Encoding]::UTF8.GetBytes($canonical), [Convert]::FromBase64String($m.signature),
            $algorithm, [Security.Cryptography.RSASignaturePadding]::Pkcs1)) { throw 'Bad Solitaire catalog signature.' }
    } finally { if ($key) { $key.Dispose() }; $cert.Dispose() }
    return $m
}

$catalog = [IO.File]::ReadAllBytes((Join-Path $ReleaseFolder 'solitaire-collection.json'))
$release = Read-SolitaireCatalog $catalog
$version = $release.version
$sha = $release.sha256

# Use the same offline PE digest, CMS signature and trust checks as the receiving PC.
if (!('SolitaireReleaseVerifier' -as [type])) {
    $helpers = Join-Path ([IO.Path]::GetTempPath()) "solitaire-check-$([guid]::NewGuid().ToString('N')).cs"
    try {
        [IO.File]::WriteAllText($helpers, @"
global using System;
global using System.IO;
global using System.Linq;
global using System.Collections.Generic;
public static class SolitaireReleaseVerifier {
    public static void Check(string path, string pin) => RemoteDebugger.AuthenticodeVerifier.VerifyPinnedTrusted(path, pin);
}
"@)
        $sources = $helpers, "$root\src\RemoteDebugger.Core\UpdatePolicy.cs", "$root\src\RemoteDebugger\AuthenticodeVerifier.cs"
        $references = (Get-ChildItem -LiteralPath "$PSHOME\ref" -Filter '*.dll').FullName + "$PSHOME\System.Security.Cryptography.Pkcs.dll"
        Add-Type -Path $sources -ReferencedAssemblies $references -CompilerOptions '/nullable:enable'
    } finally { [IO.File]::Delete($helpers) }
}

function Assert-SolitaireImage([IO.FileInfo]$Image, [string]$Description, [string]$Expected) {
    $info = $Image.VersionInfo
    if ($info.ProductName.Trim() -cne 'Solitaire Collection' -or $info.FileDescription.Trim() -cne $Description -or
        $info.ProductVersion.Trim() -cne $version -or $info.FileVersionRaw -ne [version]"$version.0" -or
        (Get-FileHash -LiteralPath $Image.FullName -Algorithm SHA256).Hash -cne $Expected) {
        throw "Unexpected version, product or file hash for $Description."
    }
    [SolitaireReleaseVerifier]::Check($Image.FullName, $pin)
}

function Write-SolitaireAssets([IO.FileStream]$Setup) {
    $software = [IO.Directory]::CreateDirectory((Join-Path $AssetRoot 'software')).FullName
    $latest = Join-Path $software 'latest.json'
    $folder = Join-Path $software $sha
    $temporary = Join-Path $software ('.staging-' + [guid]::NewGuid().ToString('N'))
    $lock = [IO.FileStream]::new((Join-Path $software '.staging.lock'), 'OpenOrCreate', 'ReadWrite', 'None', 1, 'DeleteOnClose')
    try {
        if ([IO.File]::Exists($latest)) {
            $old = Read-SolitaireCatalog ([IO.File]::ReadAllBytes($latest))
            if ([version]$old.version -gt [version]$version -or ($old.version -ceq $version -and $old.sha256 -cne $sha)) {
                throw 'Cannot downgrade or replace a published Solitaire release at the same version.'
            }
        }
        # A retry checks the entire existing payload. Older hash directories may still serve queued orders.
        $existing = [IO.Directory]::Exists($folder)
        $stage = if ($existing) { $folder } else { [IO.Directory]::CreateDirectory($temporary).FullName }
        $manifest = Join-Path $stage 'manifest.json'
        if (!$existing) { [IO.File]::WriteAllBytes($manifest, $catalog) }
        if (![Linq.Enumerable]::SequenceEqual([IO.File]::ReadAllBytes($manifest), $catalog)) { throw 'Staged catalog mismatch.' }
        $reader = [IO.BinaryReader]::new($Setup, [Text.Encoding]::UTF8, $true)
        $check = [Security.Cryptography.IncrementalHash]::CreateHash($algorithm)
        try {
            for ($i = 0; $i * 16MB -lt $Setup.Length; $i++) {
                $part = Join-Path $stage "$i.bin"
                if (!$existing) { [IO.File]::WriteAllBytes($part, $reader.ReadBytes(16MB)) }
                $data = [IO.File]::ReadAllBytes($part)
                if ($data.Length -ne [Math]::Min([long]16MB, $Setup.Length - $i * 16MB)) { throw 'Wrong software chunk size.' }
                $check.AppendData($data)
            }
            if ([Convert]::ToHexString($check.GetHashAndReset()) -cne $sha) { throw 'Staged software hash mismatch.' }
        } finally { $check.Dispose(); $reader.Dispose() }
        if (!$existing) { [IO.Directory]::Move($temporary, $folder) }
        [IO.File]::WriteAllBytes("$temporary.json", $catalog)
        [IO.File]::Move("$temporary.json", $latest, $true)
        return $latest
    } finally {
        $lock.Dispose()
        [IO.File]::Delete("$temporary.json")
        if ([IO.Directory]::Exists($temporary)) {
            [IO.File]::Delete((Join-Path $temporary 'manifest.json'))
            foreach ($n in 0..31) { [IO.File]::Delete((Join-Path $temporary "$n.bin")) }
            [IO.Directory]::Delete($temporary)
        }
    }
}

$installer = Get-Item -LiteralPath (Join-Path $ReleaseFolder "SolitaireCollection-$version-x64-Setup.exe")
$stream = $installer.OpenRead()
try {
    if ($stream.Length -ne $release.size) { throw 'Unexpected Solitaire setup size.' }
    Assert-SolitaireImage $installer 'Solitaire Collection Setup' $sha
    Assert-SolitaireImage (Get-Item -LiteralPath "$ReleaseFolder\SolitaireCollection.exe") 'Solitaire Collection' $release.gameSha256
    Assert-SolitaireImage (Get-Item -LiteralPath $Launcher) 'Solitaire Collection Launcher' $release.launcherSha256
    $manifestPath = if (!$VerifyOnly) { Write-SolitaireAssets $stream }
} finally { $stream.Dispose() }
[pscustomobject]@{
    Product = $release.product; Version = $version; SHA256 = $sha; Bytes = $release.size
    Chunks = [Math]::Ceiling($release.size / 16MB); Manifest = $manifestPath; Staged = !$VerifyOnly
}
