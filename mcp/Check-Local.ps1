param([string]$Executable = "$env:ProgramFiles\RemoteDebugger\RemoteDebugger.exe", [switch]$Install)
$ErrorActionPreference = 'Stop'
$server = Join-Path $PSScriptRoot 'RemoteDebugger.Mcp.exe'
if (![IO.Path]::IsPathRooted($Executable) -or [IO.Path]::GetFileName($Executable) -ne 'RemoteDebugger.exe') {
    throw 'Supply the installed RemoteDebugger.exe path.'
}
$publisher = Get-AuthenticodeSignature -LiteralPath $Executable
$adapter = Get-AuthenticodeSignature -LiteralPath $server
if (!$publisher.SignerCertificate -or $adapter.SignerCertificate.Thumbprint -ne $publisher.SignerCertificate.Thumbprint -or
    'HashMismatch' -in @($publisher.Status,$adapter.Status)) { throw 'RD and MCP publisher checks failed.' }

$start = New-Object Diagnostics.ProcessStartInfo
$start.FileName = $server
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $start.RedirectStandardOutput = $true
$start.EnvironmentVariables['REMOTE_DEBUGGER_EXE'] = $Executable
$bridge = [Diagnostics.Process]::Start($start)
function Invoke-BridgeCheck($id, $method, $parameters) {
    $rpc = @{jsonrpc='2.0';method=$method;params=$parameters}
    if ($id) { $rpc.id = $id }
    $bridge.StandardInput.WriteLine(($rpc | ConvertTo-Json -Compress -Depth 6))
    if ($id) {
        $line = $bridge.StandardOutput.ReadLineAsync()
        if (!$line.Wait(20000)) { throw "Timeout for $method." }
        $reply = $line.Result | ConvertFrom-Json
        if ($reply.id -ne $id -or !$reply.result) { throw "Invalid reply for $method." }
        $reply.result
    }
}
try {
    $hello = Invoke-BridgeCheck 1 initialize @{protocolVersion='2025-06-18';capabilities=@{};clientInfo=@{name='rd-check';version='1'}}
    Invoke-BridgeCheck 0 'notifications/initialized' @{}
    $tools = (Invoke-BridgeCheck 2 'tools/list' @{}).tools
    if ($hello.serverInfo.name -ne 'remote-debugger' -or $tools.Count -ne 23) { throw 'Unexpected MCP tool list.' }
    $status = (Invoke-BridgeCheck 3 'tools/call' @{name='local_status';arguments=@{timeoutSeconds=15}}).structuredContent
    if (!$status.ok -or !$status.rpcOk -or !$status.data.version -or $status.machine -ne $env:COMPUTERNAME) {
        throw "Local RD check failed. $($status.message)"
    }
} finally {
    $bridge.StandardInput.Close()
    if (!$bridge.WaitForExit(8000)) { $bridge.Kill() }
    $bridge.Dispose()
}

$result = [ordered]@{machine=$status.machine;desktop=$status.data.version;bridge=$hello.serverInfo.version;tools=$tools.Count}
if ($Install) {
    $homeDir = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $env:USERPROFILE '.codex' }
    $file = Join-Path $homeDir 'config.toml'
    $old = if (Test-Path -LiteralPath $file) { [IO.File]::ReadAllText($file) } else { '' }
    $command = 'command = ' + (ConvertTo-Json -InputObject $server -Compress)
    $app = 'REMOTE_DEBUGGER_EXE = ' + (ConvertTo-Json -InputObject $Executable -Compress)
    $block = @('[mcp_servers.remote-debugger]', $command, 'args = []', 'startup_timeout_sec = 20', 'tool_timeout_sec = 330',
        '', '[mcp_servers.remote-debugger.env]', $app) -join [Environment]::NewLine
    if ($old.Contains($block)) { $result.registration = 'unchanged' }
    elseif ($old -match 'remote-debugger|(?m)^\s*mcp_servers\s*=') {
        $result.registration = 'merge_required'
        $result.block = $block
    } else {
        [void][IO.Directory]::CreateDirectory($homeDir)
        $tmp = "$file.rd-$([guid]::NewGuid().ToString('N'))"
        [IO.File]::WriteAllText($tmp, $old + [Environment]::NewLine + $block + [Environment]::NewLine)
        if (Test-Path -LiteralPath $file) {
            if ([IO.File]::ReadAllText($file) -cne $old) { throw 'Config changed during registration.' }
            $result.backup = "$file.before-rd-$([guid]::NewGuid().ToString('N'))"
            [IO.File]::Replace($tmp, $file, $result.backup)
        } else { [IO.File]::Move($tmp,$file) }
        $result.registration = 'installed'
    }
    $result.config = $file
}
[pscustomobject]$result
