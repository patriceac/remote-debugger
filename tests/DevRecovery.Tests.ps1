#Requires -Version 7.4
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates

$ErrorActionPreference = 'Stop'
$recovery = Join-Path $PSScriptRoot '../scripts/Dev-Recovery.ps1'
$scratch = Join-Path ([IO.Path]::GetTempPath()) "rd-recovery-$([guid]::NewGuid().ToString('N'))"
$source = Join-Path $scratch 'Original profile'
$target = Join-Path $scratch 'Restored profile'
$drive = Join-Path $scratch 'My Drive\Dev'
$build = Join-Path $source 'RemoteDebugger-build'
$archive = Join-Path $drive 'RemoteDebugger-Dev-Recovery.rdbackup'
$promptFile = Join-Path $drive 'RemoteDebugger-Dev-Restore.md'
$fixturePassword = [Convert]::ToHexString([RandomNumberGenerator]::GetBytes(24))
function Read-Host([string]$Prompt, [switch]$AsSecureString) {
    if (!$AsSecureString) { throw 'Expected a masked password prompt.' }
    ConvertTo-SecureString $fixturePassword -AsPlainText -Force
}
function New-TestSigner($folder, $store, $passwordFile) {
    $rsa = [RSA]::Create(3072)
    $request = [CertificateRequest]::new('CN=RD test', $rsa, [HashAlgorithmName]::SHA256, [RSASignaturePadding]::Pkcs1)
    $cert = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-1), [DateTimeOffset]::UtcNow.AddDays(1))
    try {
        $pwdText = [Convert]::ToHexString([RandomNumberGenerator]::GetBytes(32))
        [IO.File]::WriteAllBytes("$folder\$store", $cert.Export([X509ContentType]::Pfx, $pwdText))
        [IO.File]::WriteAllBytes("$folder\$passwordFile", [ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($pwdText), $null, [DataProtectionScope]::CurrentUser))
        if ($store -eq 'publisher.pfx') { [IO.File]::WriteAllBytes("$folder\publisher.cer", $cert.Export([X509ContentType]::Cert)) }
    } finally { $cert.Dispose(); $rsa.Dispose() }
}
function Assert-RestoreRejected {
    try { & $recovery -Action Restore -LocalRoot $target -Directory $drive } catch { return }
    throw 'Unsafe restore was accepted.'
}

$null = New-Item -ItemType Directory -Path $scratch
try {
    $null = New-Item -ItemType Directory -Path $target,$drive,"$build\signing","$build\android-signing","$source\RemoteDebugger"
    New-TestSigner "$build\signing" publisher.pfx publisher.password.dpapi
    New-TestSigner "$build\android-signing" remote-debugger-android.p12 password.dpapi
    $dummy = [Convert]::ToBase64String([byte[]]::new(16))
    $envelope = @{ Format='RemoteDebugger.ProtectedSetup.v1'; ProfileId=[guid]::NewGuid().ToString('N')
        Salt=$dummy; Nonce=[Convert]::ToBase64String([byte[]]::new(12)); Ciphertext=$dummy; Tag=$dummy } | ConvertTo-Json
    Set-Content -LiteralPath "$build\controller-activation.rdphone","$source\RemoteDebugger\RemoteDebugger-Admin.rdadmin","$source\RemoteDebugger\RemoteDebugger-Protected.rdrelay" -Value $envelope
    Set-Content -LiteralPath "$build\mobile-controller.sha256" -Value ('A' * 64)
    & $recovery -Action Initialize -LocalRoot $source -Directory $drive
    $before = (Get-FileHash -LiteralPath $archive).Hash
    & $recovery -Action Refresh -LocalRoot $source -Directory $drive
    if ((Get-FileHash -LiteralPath $archive).Hash -ne $before) { throw 'Unchanged inputs rewrote the archive.' }
    Set-Content -LiteralPath "$build\mobile-controller.sha256" -Value ('B' * 64)
    & $recovery -Action Refresh -LocalRoot $source -Directory $drive
    $after = (Get-FileHash -LiteralPath $archive).Hash
    if ($after -eq $before -or (Get-Content -LiteralPath $promptFile -Raw) -notmatch $after) { throw 'Recovery pair is stale.' }

    # Use only the downloaded pair for the restore, without the checkout or its template.
    $prompt = [IO.File]::ReadAllText($promptFile)
    $embedded = [regex]::Match($prompt, '(?s)```powershell\n(.+?)\n```').Groups[1].Value + [char]10
    $recovery = Join-Path $scratch 'Restore-Dev.ps1'
    [IO.File]::WriteAllText($recovery, $embedded)
    if (!$prompt.Contains((Get-FileHash -LiteralPath $recovery).Hash)) { throw 'Embedded helper checksum mismatch.' }
    $fixturePassword += 'x'
    Assert-RestoreRejected
    if (Get-ChildItem -LiteralPath $target -File -Recurse -Force) { throw 'Wrong password left restored files.' }
    $fixturePassword = $fixturePassword.TrimEnd('x')
    $bytes = [IO.File]::ReadAllBytes($archive)
    $bytes[-1] = $bytes[-1] -bxor 1
    [IO.File]::WriteAllBytes($archive, $bytes)
    Assert-RestoreRejected
    $bytes[-1] = $bytes[-1] -bxor 1
    [IO.File]::WriteAllBytes($archive, $bytes)
    & $recovery -Action Restore -LocalRoot $target -Directory $drive
    & $recovery -Action Verify -LocalRoot $target -Directory $drive
    $existing = Join-Path $target 'RemoteDebugger-build\mobile-controller.sha256'
    Set-Content -LiteralPath $existing -Value ('C' * 64)
    Assert-RestoreRejected
    if ((Get-Content -LiteralPath $existing) -ne ('C' * 64)) { throw 'Overwrote conflicting local identity.' }
} finally {
    if ((Resolve-Path -LiteralPath $scratch).Path -ne $scratch -or (Get-Item -LiteralPath $scratch).LinkType -or
        (Get-ChildItem -LiteralPath $scratch -Recurse -Force -Attributes ReparsePoint)) { throw 'Unexpected test path.' }
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
