#Requires -Version 7.0
using namespace System.IO
using namespace System.Security.Cryptography
using namespace System.Security.Cryptography.X509Certificates
using namespace System.Runtime.InteropServices
using namespace System.Text

param(
    [Parameter(Mandatory)][ValidateSet('Initialize','Refresh','Restore','Verify')][string]$Action,
    [string]$Directory = (Join-Path $env:USERPROFILE 'My Drive\Dev'),
    [string]$LocalRoot = (Join-Path $env:USERPROFILE 'AppData\Local')
)
$ErrorActionPreference = 'Stop'
$build = Join-Path $LocalRoot 'RemoteDebugger-build'
$cache = Join-Path $build 'dev-recovery.dpapi'
$archive = Join-Path $Directory 'RemoteDebugger-Dev-Recovery.rdbackup'
$promptFile = Join-Path $Directory 'RemoteDebugger-Dev-Restore.md'
$scope = [DataProtectionScope]::CurrentUser
$magic = [Encoding]::ASCII.GetBytes('RDDEV001')
if ($Action -eq 'Refresh' -and ![File]::Exists($cache)) {
    if ([File]::Exists($archive)) { Write-Warning 'Restore the RD development backup on this PC to enable refresh.' }
    return
}
if ($PSVersionTable.PSVersion -lt [version]'7.4') { throw 'RD developer recovery needs PowerShell 7.4 or newer.' }
if (![Directory]::Exists($Directory)) { throw 'Recovery folder unavailable. Check Google Drive sync.' }
if ($Action -eq 'Initialize' -and ([File]::Exists($cache) -or [File]::Exists($archive) -or [File]::Exists($promptFile))) {
    throw 'Recovery already exists. Use Restore or Refresh to keep the current password and identities.'
}

# Some packaged Windows hosts redirect the publisher files to their per-app cache.
$sign = Join-Path $build 'signing'
$redirected = Join-Path $LocalRoot 'Packages\openai.codex_2p2nqsd0c76g0\LocalCache\Local\RemoteDebugger-build\signing'
if ([File]::Exists("$redirected\publisher.pfx")) {
    if ([File]::Exists("$sign\publisher.pfx") -and (Get-FileHash "$sign\publisher.pfx").Hash -ne (Get-FileHash "$redirected\publisher.pfx").Hash) {
        throw 'Two different Windows publishers exist. Resolve the signing path before proceeding.'
    }
    $sign = $redirected
}
# Version 1 has a fixed order. No paths or executable instructions come from the archive.
$paths = @("$sign\publisher.pfx", "$sign\publisher.password.dpapi", "$sign\publisher.cer",
    "$build\android-signing\remote-debugger-android.p12", "$build\android-signing\password.dpapi",
    "$build\mobile-controller.sha256", "$build\controller-activation.rdphone",
    "$LocalRoot\RemoteDebugger\RemoteDebugger-Admin.rdadmin", "$LocalRoot\RemoteDebugger\RemoteDebugger-Protected.rdrelay")

function Read-RecoveryKey([string]$Message, [byte[]]$Salt) {
    $secret = Read-Host $Message -AsSecureString
    if (!$secret -or $secret.Length -lt 16) { throw 'Use at least 16 characters for the recovery password.' }
    $ptr = [Marshal]::SecureStringToGlobalAllocUnicode($secret)
    $chars = [char[]]::new($secret.Length)
    try {
        [Marshal]::Copy($ptr, $chars, 0, $chars.Length)
        $utf8 = [Encoding]::UTF8.GetBytes($chars)
        try { return ,([Rfc2898DeriveBytes]::Pbkdf2($utf8, $Salt, 1000000, [HashAlgorithmName]::SHA256, 32)) }
        finally { [Array]::Clear($utf8) }
    } finally { [Array]::Clear($chars); [Marshal]::ZeroFreeGlobalAllocUnicode($ptr); $secret.Dispose() }
}

function Read-LocalRecord([string]$Path) {
    $file = Get-Item -LiteralPath $Path
    if ($file.LinkType -or $file.Length -lt 1 -or $file.Length -gt 65536) { throw "Invalid recovery input: $($file.Name)" }
    $data = [File]::ReadAllBytes($Path)
    if ($Path.EndsWith('.dpapi')) { return ,([ProtectedData]::Unprotect($data, $null, $scope)) }
    return ,$data
}

function Test-DevRecords($Records) {
    foreach ($i in 0,3) {
        $password = [Security.SecureString]::new()
        try {
            foreach ($b in $Records[$i+1]) { $password.AppendChar([char]$b) } # Generated hex passwords.
            $cert = [X509Certificate2]::new($Records[$i], $password, [X509KeyStorageFlags]::EphemeralKeySet)
            try {
                if (!$cert.HasPrivateKey) { throw 'Missing private signing key.' }
                if ($i -eq 0 -and ![CryptographicOperations]::FixedTimeEquals($cert.RawData, $Records[2])) {
                    throw 'Windows signing certificate mismatch.'
                }
            } finally { $cert.Dispose() }
        } finally { $password.Dispose() }
    }
    if ([Encoding]::UTF8.GetString($Records[5]).Trim() -notmatch '^[A-Fa-f0-9]{64}$') { throw 'Invalid controller fingerprint.' }
    foreach ($i in 6..8) {
        $setup = [Encoding]::UTF8.GetString($Records[$i]) | ConvertFrom-Json
        if ($setup.format -cne 'RemoteDebugger.ProtectedSetup.v1' -or $setup.profileId -notmatch '^[a-f0-9]{32}$' -or
            [Convert]::FromBase64String($setup.salt).Length -ne 16 -or [Convert]::FromBase64String($setup.nonce).Length -ne 12 -or
            [Convert]::FromBase64String($setup.tag).Length -ne 16 -or [Convert]::FromBase64String($setup.ciphertext).Length -notin 1..8192 -or
            ($setup.PSObject.Properties.Name | Where-Object { $_ -notin 'format','profileId','salt','nonce','ciphertext','tag' })) {
            throw 'Expected a protected RD enrollment file.'
        }
    }
}

function Write-RecoveryFile([string]$Path, [byte[]]$Bytes, [bool]$Replace = $false) {
    $null = [Directory]::CreateDirectory([Path]::GetDirectoryName($Path))
    $temp = $Path + '.' + [Guid]::NewGuid().ToString('N') + '.tmp'
    try {
        [File]::WriteAllBytes($temp, $Bytes)
        [File]::Move($temp, $Path, $Replace)
    } finally { [File]::Delete($temp) }
}

# 8-byte magic, 32-byte salt, 12-byte nonce, 16-byte tag, then authenticated ciphertext.
function Open-Recovery([byte[]]$Blob, [byte[]]$Key) {
    $plain = [byte[]]::new($Blob.Length - 68)
    $cipher = [AesGcm]::new($Key, 16)
    try {
        $cipher.Decrypt($Blob[40..51], $Blob[68..($Blob.Length-1)], $Blob[52..67], $plain, $Blob[0..39])
        return ,$plain
    } catch { [Array]::Clear($plain); throw 'Recovery authentication failed. Check the password and backup.' }
    finally { $cipher.Dispose() }
}

function Save-RecoveryPair([byte[]]$Blob) {
    $sha = [Convert]::ToHexString([SHA256]::HashData($Blob))
    $helper = [File]::ReadAllText($PSCommandPath).Replace([Environment]::NewLine, [string][char]10).TrimEnd()
    $helperHash = [Convert]::ToHexString([SHA256]::HashData([Encoding]::UTF8.GetBytes($helper + [char]10)))
    $template = [File]::ReadAllText((Join-Path $PSScriptRoot 'Restore-Dev.md')).Replace([Environment]::NewLine, [string][char]10)
    $prompt = $template.Replace('{{sha256}}',$sha).Replace('{{scriptHash}}',$helperHash).Replace('{{script}}',$helper)
    if (![File]::Exists($archive) -or (Get-FileHash -LiteralPath $archive).Hash -ne $sha) {
        Write-RecoveryFile $archive $Blob ($Action -eq 'Refresh')
    }
    if (![File]::Exists($promptFile) -or [File]::ReadAllText($promptFile) -cne $prompt) {
        Write-RecoveryFile $promptFile ([Encoding]::UTF8.GetBytes($prompt)) ($Action -eq 'Refresh')
    }
    if ((Get-FileHash -LiteralPath $archive).Hash -ne $sha -or [File]::ReadAllText($promptFile) -cne $prompt) {
        throw 'Recovery files failed readback.'
    }
}

$records = [object[]]::new($paths.Length)
$key = $cached = $plain = $payload = $blob = $confirm = $null
$buffer = [MemoryStream]::new(1MB)
try {
    if ([File]::Exists($archive)) {
        $size = (Get-Item -LiteralPath $archive).Length
        if ($size -le 68 -or $size -gt 1MB) { throw 'Invalid recovery file size.' }
        $blob = [File]::ReadAllBytes($archive)
        if (![CryptographicOperations]::FixedTimeEquals($magic, [byte[]]$blob[0..7])) { throw 'Unknown recovery format.' }
        $salt = [byte[]]$blob[8..39]
    } elseif ($Action -in 'Verify','Restore') { throw 'Missing RD recovery file.' }
    if ([File]::Exists($cache)) {
        $cached = [ProtectedData]::Unprotect([File]::ReadAllBytes($cache), $magic, $scope)
        if ($cached.Length -ne 64) { throw 'Invalid recovery key cache.' }
        if ($blob -and ![CryptographicOperations]::FixedTimeEquals($salt, [byte[]]$cached[0..31])) { throw 'Different recovery identity already in use.' }
        $salt = [byte[]]$cached[0..31]
    }
    if ($Action -in 'Initialize','Refresh') {
        for ($i = 0; $i -lt $paths.Length; $i++) { $records[$i] = Read-LocalRecord $paths[$i] }
        Test-DevRecords $records
    }
    if ($Action -eq 'Initialize') {
        $salt = [RandomNumberGenerator]::GetBytes(32)
        Write-Host 'Remote Debugger development backup' -ForegroundColor Cyan
        Write-Host 'Save a unique recovery password (16+ characters) in your password manager. It cannot be reset from Drive.'
        do {
            $key = Read-RecoveryKey 'New backup password' $salt
            $confirm = Read-RecoveryKey 'Confirm backup password' $salt
            if ([CryptographicOperations]::FixedTimeEquals($key, $confirm)) { break }
            [Array]::Clear($key)
            [Array]::Clear($confirm)
            Write-Host 'Passwords differ. Please enter both again.' -ForegroundColor Yellow
        } while ($true)
    } elseif ($Action -eq 'Restore') {
        $key = Read-RecoveryKey 'Remote Debugger backup password' $salt
    } else {
        if (!$cached) { throw 'Restore this backup before verifying or updating it.' }
        $key = [byte[]]$cached[32..63]
    }
    if ($blob) { $plain = Open-Recovery $blob $key }
    if ($Action -in 'Restore','Verify') {
        $reader = [BinaryReader]::new([MemoryStream]::new($plain, $false))
        try {
            for ($i = 0; $i -lt $paths.Length; $i++) {
                $n = $reader.ReadInt32()
                if ($n -lt 1 -or $n -gt 65536 -or $n -gt ($plain.Length - $reader.BaseStream.Position)) { throw 'Invalid record.' }
                $records[$i] = $reader.ReadBytes($n)
            }
            if ($reader.BaseStream.Position -ne $plain.Length) { throw 'Unexpected recovery data.' }
        } finally { $reader.Dispose() }
        Test-DevRecords $records
        # Preflight the entire destination before writing any file. Never overwrite another identity.
        for ($i = 0; $i -lt $paths.Length; $i++) {
            if ($Action -eq 'Restore' -and ![File]::Exists($paths[$i])) { continue }
            $existing = Read-LocalRecord $paths[$i]
            try {
                if (![CryptographicOperations]::FixedTimeEquals($existing, $records[$i])) {
                    throw "Conflicting file: $([Path]::GetFileName($paths[$i])). Nothing overwritten."
                }
            } finally { [Array]::Clear($existing) }
        }
        if ($Action -eq 'Restore') {
            for ($i = 0; $i -lt $paths.Length; $i++) {
                if ([File]::Exists($paths[$i])) { continue }
                $data = $records[$i]
                if ($paths[$i].EndsWith('.dpapi')) { $data = [ProtectedData]::Protect($data, $null, $scope) }
                Write-RecoveryFile $paths[$i] $data
            }
        }
    } else {
        $writer = [BinaryWriter]::new($buffer, [Encoding]::UTF8, $true)
        try {
            for ($i = 0; $i -lt $paths.Length; $i++) {
                $writer.Write([int]$records[$i].Length)
                $writer.Write([byte[]]$records[$i])
            }
        } finally { $writer.Dispose() }
        $payload = $buffer.ToArray()
        if (!$plain -or ![CryptographicOperations]::FixedTimeEquals($payload, $plain)) {
            $nonce = [RandomNumberGenerator]::GetBytes(12)
            $tag = [byte[]]::new(16)
            $ciphertext = [byte[]]::new($payload.Length)
            $header = [byte[]]($magic + $salt)
            $aes = [AesGcm]::new($key,16)
            try { $aes.Encrypt($nonce,$payload,$ciphertext,$tag,$header) } finally { $aes.Dispose() }
            $blob = [byte[]]($header + $nonce + $tag + $ciphertext)
            $check = Open-Recovery $blob ($confirm ?? $key)
            try {
                if (![CryptographicOperations]::FixedTimeEquals($payload, $check)) { throw 'Backup self-check failed.' }
            } finally { [Array]::Clear($check) }
        }
        Save-RecoveryPair $blob
    }
    if (!$cached) {
        $cached = [byte[]]::new(64)
        $salt.CopyTo($cached,0)
        $key.CopyTo($cached,32)
        Write-RecoveryFile $cache ([ProtectedData]::Protect($cached, $magic, $scope))
    }
    if ($Action -ne 'Refresh') { Write-Host "RD recovery $Action succeeded. Both signing identities and protected setup files checked." }
} finally {
    foreach ($record in $records) { if ($null -ne $record) { [Array]::Clear($record) } }
    foreach ($bytes in $key,$cached,$plain,$payload,$confirm) { if ($null -ne $bytes) { [Array]::Clear($bytes) } }
    [Array]::Clear($buffer.GetBuffer())
    $buffer.Dispose()
}
