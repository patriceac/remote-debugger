# Disposable interop peer for the Rust migration. No installed profile or network.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..\..").Path
$null = [Reflection.Assembly]::LoadFrom("$env:USERPROFILE\.nuget\packages\bouncycastle.cryptography\2.7.0\lib\net6.0\BouncyCastle.Cryptography.dll")
$null = [Reflection.Assembly]::LoadFrom("$root\src\RemoteDebugger.Core\bin\Release\net8.0\RemoteDebugger.Core.dll")
$read = [Console]::OpenStandardInput()
$write = [Console]::OpenStandardOutput()
function Read-Payload {
    [byte[]]$header = [byte[]]::new(4)
    $read.ReadExactly($header,0,4)
    $length = [Net.IPAddress]::NetworkToHostOrder([BitConverter]::ToInt32($header, 0))
    if ($length -le 0 -or $length -gt 16384) {throw 'Bad test frame'}
    $bytes = [byte[]]::new($length)
    $read.ReadExactly($bytes,0,$length)
    [Text.Encoding]::UTF8.GetString($bytes) | ConvertFrom-Json
}
function Send-Payload($obj) {
    $payload = [Text.Encoding]::UTF8.GetBytes([RemoteDebugger.Core.Json]::Text($obj))
    $write.Write([BitConverter]::GetBytes([Net.IPAddress]::HostToNetworkOrder([int]$payload.Length)),0,4)
    $write.Write($payload,0,$payload.Length)
    $write.Flush()
}
function Read-Round($value) {
    [RemoteDebugger.Core.PakeMessage]::new($value.participantId,[string[]]$value.values)
}
$req = Read-Payload
if ($req.operation -ne 'pair.v2' -or $req.args.protocol -ne 'RemoteDebugger.Pair.JPAKE.v2' -or
    $req.args.binarySha256 -ne ('D'*64) -or $req.binarySha256 -ne $req.args.binarySha256) { throw 'Incorrect pair request' }
$exchange = [RemoteDebugger.Core.PairingExchange]::new('agent',('B'*64),('C'*64),('D'*64))
try {
    $round = $exchange.Round1()
    $exchange.ReceiveRound1((Read-Round $req.args.round))
    Send-Payload ([RemoteDebugger.Core.Reply]::Success($req.id,$round))
    $round = $exchange.Round2()
    $exchange.ReceiveRound2((Read-Round (Read-Payload)))
    Send-Payload $round
    $round = $exchange.Round3()
    $exchange.ReceiveRound3((Read-Round (Read-Payload)))
    Send-Payload $round
    if (!$exchange.VerifyProof((Read-Payload).proof,'controller','')) { throw 'Controller proof failed' }
    $token = 'E'*64
    Send-Payload ([RemoteDebugger.Core.Reply]::Success($req.id,@{token=$token;proof=$exchange.Proof('agent',$token)}))
} finally { $exchange.Dispose() }
