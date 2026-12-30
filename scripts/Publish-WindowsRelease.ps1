#Requires -Version 7.0
param([switch]$Deploy)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$release = Join-Path $root 'artifacts\release'
$relay = Join-Path $root 'relay'
$assets = Join-Path $relay 'android-release'
$windows = Join-Path $assets 'windows'
$latest = Join-Path $windows 'latest.json'
$app = Get-Item -LiteralPath "$release\RemoteDebugger.exe"
$build = Get-Content -LiteralPath "$release\build-info.json" -Raw | ConvertFrom-Json
if ($build.localTrial) { throw 'Local trial builds cannot be published.' }
$version = [string]$build.version
$commit = & git -C $root rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $build.sourceCommit -cne $commit -or $build.sourceDirty -isnot [bool] -or $build.sourceDirty -or
    $build.updaterSha256 -cnotmatch '^[A-F0-9]{64}$' -or $version -cnotmatch '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$' -or
    $app.VersionInfo.FileVersionRaw -ne [version]"$version.0" -or $app.Length -lt 1 -or $app.Length -gt 512MB) {
    throw 'Build a clean signed Windows release with the independent updater from this commit first.'
}
& "$PSScriptRoot\Assert-ReleaseVersion.ps1"
$signing = Join-Path $env:LOCALAPPDATA 'RemoteDebugger-build\signing'
if (!(Test-Path -LiteralPath "$signing\publisher.pfx")) {
    $signing = Join-Path $env:LOCALAPPDATA 'Packages\openai.codex_2p2nqsd0c76g0\LocalCache\Local\RemoteDebugger-build\signing'
}

# Keep the file open against replacement throughout verification and staging.
$stream = $app.OpenRead()
try {
    $sha = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
    if ($sha -cne $build.executableSha256 -or $stream.Length -ne $app.Length) { throw 'Windows release changed since the signed build.' }
    $product = 'RemoteDebugger.Windows.v1'
    if (Test-Path -LiteralPath $latest) {
        $previous = Get-Content -LiteralPath $latest -Raw | ConvertFrom-Json
        if ($previous.product -cne $product -or [version]$previous.version -gt [version]$version -or
            ([version]$previous.version -eq [version]$version -and $previous.sha256 -cne $sha)) {
            throw 'Cannot downgrade or replace an existing Windows release at the same version.'
        }
    }

    $plain = [Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes("$signing\publisher.password.dpapi"),
        $null, [Security.Cryptography.DataProtectionScope]::CurrentUser)
    $cert = $key = $null
    try {
        $cert = [Security.Cryptography.X509Certificates.X509Certificate2]::new("$signing\publisher.pfx",
            [Text.Encoding]::UTF8.GetString($plain), [Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet)
        $signer = (Get-AuthenticodeSignature -LiteralPath $app.FullName).SignerCertificate
        $algorithm = [Security.Cryptography.HashAlgorithmName]::SHA256
        if (!$signer -or $cert.GetCertHashString($algorithm) -cne $signer.GetCertHashString($algorithm)) {
            throw 'The Windows executable does not match the enrolled release publisher.'
        }
        $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($cert)
        $message = [Text.Encoding]::UTF8.GetBytes("$product|$version|$sha|$($app.Length)")
        $signature = $key.SignData($message, $algorithm, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    } finally {
        [Security.Cryptography.CryptographicOperations]::ZeroMemory($plain)
        if ($key) { $key.Dispose() }
        if ($cert) { $cert.Dispose() }
    }

    # Content-addressed chunks are never visible as a release until the manifest moves into place.
    $directory = Join-Path $windows $sha
    $null = New-Item -ItemType Directory -Force -Path $directory
    $stream.Position = 0
    $reader = [IO.BinaryReader]::new($stream)
    $check = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
    try {
        for ($i = 0; $stream.Position -lt $stream.Length; $i++) {
            $part = Join-Path $directory "$i.bin"
            [IO.File]::WriteAllBytes("$part.new", $reader.ReadBytes(16MB))
            $check.AppendData([IO.File]::ReadAllBytes("$part.new"))
            [IO.File]::Move("$part.new", $part, $true)
        }
        if ([Convert]::ToHexString($check.GetHashAndReset()) -cne $sha) { throw 'Staged update failed verification.' }
    } finally { $check.Dispose(); $reader.Dispose() }
    $manifest = [ordered]@{
        product = $product
        version = $version
        sha256 = $sha
        size = $app.Length
        signature = [Convert]::ToBase64String($signature)
    }
    [IO.File]::WriteAllText("$latest.new", ($manifest | ConvertTo-Json -Compress))
    [IO.File]::Move("$latest.new", $latest, $true)
} finally { $stream.Dispose() }

if ($Deploy) {
    # The Worker publishes the Android files and the Windows feed together.
    $changes = & git -C $root status --porcelain -- relay
    if ($LASTEXITCODE -ne 0 -or $changes) { throw 'The relay source must match the release commit before deployment.' }
    foreach ($name in 'latest','migration-9005') {
        $android = Get-Content -LiteralPath "$assets\$name.json" -Raw | ConvertFrom-Json
        if ((Get-FileHash -LiteralPath "$assets\$name.apk").Hash -ne $android.sha256) { throw "Android asset mismatch for $name." }
    }
    if (!(Test-Path -LiteralPath "$assets\receiver.apk" -PathType Leaf)) { throw 'Missing Android receiver.' }
    Push-Location $relay
    try {
        $identity = & npx.cmd --no-install wrangler whoami 2>&1
        if ($LASTEXITCODE -ne 0 -or ($identity -join ' ') -notmatch 'logged in') { throw 'Sign in to Wrangler before deployment.' }
        & npx.cmd --no-install wrangler deploy
        if ($LASTEXITCODE -ne 0) { throw 'Windows release deployment failed.' }
    } finally { Pop-Location }
}
[pscustomobject]@{ Version = $version; SHA256 = $sha; Bytes = $app.Length; Chunks = $i; Manifest = $latest; Deployed = [bool]$Deploy }
