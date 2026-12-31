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
. "$PSScriptRoot\WindowsRust.ps1"
$algorithm = [Security.Cryptography.HashAlgorithmName]::SHA256
$AssetRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($AssetRoot)
$ReleaseFolder = (Get-Item -LiteralPath $ReleaseFolder).FullName
if (!$Launcher) { $Launcher = Join-Path $ReleaseFolder '..\obj\SignedSetup\Launcher\SolitaireCollection.exe' }

$verifier = Invoke-WindowsRust {
    & cargo.exe build --manifest-path "$root\src\native\update-job\Cargo.toml" --example verify-solitaire --release --locked --offline
    if ($LASTEXITCODE) { throw 'Could not build the offline package verifier.' }
    (Get-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\examples\verify-solitaire.exe").FullName
}

function Read-SolitaireCatalog([byte[]]$Bytes) {
    if (!$Bytes.Length -or $Bytes.Length -gt 16384) { throw 'Invalid software catalog size.' }
    $verified = & $verifier catalog ([Convert]::ToBase64String($Bytes))
    if ($LASTEXITCODE) { throw 'Invalid signed Solitaire catalog.' }
    $verified | ConvertFrom-Json
}

$catalog = [IO.File]::ReadAllBytes((Join-Path $ReleaseFolder 'solitaire-collection.json'))
$release = Read-SolitaireCatalog $catalog
$version = $release.version
$sha = $release.sha256

function Assert-SolitaireImage([IO.FileInfo]$Image, [string]$Description, [string]$Expected) {
    $info = $Image.VersionInfo
    if ($info.ProductName.Trim() -cne 'Solitaire Collection' -or $info.FileDescription.Trim() -cne $Description -or
        $info.ProductVersion.Trim() -cne $version -or $info.FileVersionRaw -ne [version]"$version.0") {
        throw "Unexpected version, product or file hash for $Description."
    }
    & $verifier image $Image.FullName $Expected
    if ($LASTEXITCODE) { throw "Invalid publisher or file hash for $Description." }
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
