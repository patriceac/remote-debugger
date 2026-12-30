# Disposable phone keys live only in this test process. No network or RD profile.
using namespace System.Security.Cryptography
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..\..").Path
$null = [Reflection.Assembly]::LoadFrom("$root\src\RemoteDebugger.Core\bin\Release\net8.0\RemoteDebugger.Core.dll")
$signing = [ECDsa]::Create([ECCurve+NamedCurves]::nistP256)
$exchange = [ECDiffieHellman]::Create([ECCurve+NamedCurves]::nistP256)
$request = [RemoteDebugger.Core.MobileEnrollmentRequest]::new(
    [Convert]::ToBase64String($signing.ExportSubjectPublicKeyInfo()),
    [Convert]::ToBase64String($exchange.ExportSubjectPublicKeyInfo()))
$context = [RemoteDebugger.Core.MobileEnrollment]::Context($request)
[Console]::WriteLine([RemoteDebugger.Core.Json]::Text($request))
$test = [Console]::ReadLine() | ConvertFrom-Json
$authority = [ECDsa]::Create()
$used = 0
$authority.ImportSubjectPublicKeyInfo([Convert]::FromBase64String($test.authority),[ref]$used)
$group = 'A'*64
foreach($role in @('receiver','controller','large')) {
    $packet = $test.$role
    $envelope = [RemoteDebugger.Core.MobileEnrollmentEnvelope]::new(
        $packet.format, $packet.ephemeralKey, $packet.nonce, $packet.ciphertext, $packet.signature)
    if ($packet.format -ne [RemoteDebugger.Core.MobileEnrollment]::Format -or
        !$authority.VerifyData($envelope.SignedMessage(),[Convert]::FromBase64String($packet.signature),[HashAlgorithmName]::SHA256)) {
        throw 'Envelope signature invalid'
    }
    $sender = [ECDiffieHellman]::Create()
    $sender.ImportSubjectPublicKeyInfo([Convert]::FromBase64String($packet.ephemeralKey),[ref]$used)
    $key = $exchange.DeriveKeyFromHash($sender.PublicKey,[HashAlgorithmName]::SHA256,$null,$context)
    $data = [Convert]::FromBase64String($packet.ciphertext)
    $plain = [byte[]]::new($data.Length-16)
    $aes = [AesGcm]::new($key,16)
    $aes.Decrypt([Convert]::FromBase64String($packet.nonce), [byte[]]$data[0..($plain.Length-1)],
        [byte[]]$data[$plain.Length..($data.Length-1)], $plain, $context)
    $access = [Text.Encoding]::UTF8.GetString($plain) | ConvertFrom-Json
    if ($access.internet.groupId -ne $group -or $access.internet.relayUrl -ne 'https://example.test') {
        throw 'Profile mismatch'
    }
    if ($role -eq 'receiver') {
        if ($access.role -ne 'receiver' -or $access.credential -or $access.computers -or $access.certificate -or
            $access.relayBinding -ne $group -or $access.expiresUnix -ne $test.expires) { throw 'Incorrect receiver role' }
    } else {
        $leaf = [X509Certificates.X509Certificate2]::new([Convert]::FromBase64String($access.certificate))
        $credential = [RemoteDebugger.Core.MobileController]::FromCertificate(
            $leaf,[DateTimeOffset]::UtcNow,$group,$test.authority)
        if ($access.role -ne 'controller' -or !$credential -or $credential.PublicKey -cne $request.PublicKey -or
            $credential.Signature -cne $access.credential.signature -or $credential.ExpiresUnix -ne $test.expires -or
            $leaf.Extensions['2.5.29.19'].CertificateAuthority -or !$leaf.Extensions['2.5.29.37'].Critical -or
            $leaf.Extensions['2.5.29.37'].EnhancedKeyUsages[0].Value -ne '1.3.6.1.5.5.7.3.2') {
            throw 'Invalid mobile controller credential'
        }
        if (($role -eq 'large') -ne ($null -eq $access.computers)) { throw 'Incorrect roster size fallback' }
    }
}
