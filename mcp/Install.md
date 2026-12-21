# Install Remote Debugger MCP on this Windows PC

Please set up Remote Debugger MCP for my current Windows account. Carry out the installation and verify it. I should only need to handle Windows approval and enter my own passwords. Keep existing Codex settings and any live support session intact.

## Find the recovery files

Look beside this prompt, then in `%USERPROFILE%\My Drive\Dev`. If Drive isn't synced, use my Google Drive connection to list **My Drive → Dev** and download the required files to a temporary local folder. If neither source is accessible, ask me to connect Drive or supply the missing files.

Use `RemoteDebugger-MCP-Recovery.zip` for MCP **{{version}}**. Verify its SHA-256 with `Get-FileHash` before extracting anything.

```text
{{sha256}}
```

If I supplied an older prompt, look up the latest `RemoteDebugger-MCP-Install.md` and ZIP together in my private Dev folder. Only use the matching pair. Stop if the current checksum fails.

## Check the desktop client

Use the installed `RemoteDebugger.exe`, normally in `%ProgramFiles%\RemoteDebugger`. If missing or older than 0.8.4, find the newest `RemoteDebugger-*-Private-Setup.exe` in Dev by numeric version. Verify the setup file against the Drive checksum and its Authenticode signer before launching the installer. {{publisher}}

Select **Authorize device updates** for controller access and let me enter the setup passphrase and admin password in RD. Never request passwords in chat. Leave support permissions unchanged. If I want to control this PC from my phone, remind me where to enable **Support enabled**. Open the installed client if it is closed. It can stay in the tray.

## Register and test

Use PowerShell as the signed-in user. Set `$zip` to the verified local ZIP path and `$exe` to the installed client's absolute path. The ZIP includes Node and all dependencies. For an existing destination, verify its files against the ZIP before reuse or choose a fresh permanent folder.

```powershell
$ErrorActionPreference = 'Stop'
$dest = Join-Path $env:LOCALAPPDATA 'RemoteDebugger-MCP\{{version}}-{{shortHash}}'
if (!(Test-Path -LiteralPath $dest)) {
    Expand-Archive -LiteralPath $zip -DestinationPath $dest
}
$node = Join-Path $dest 'mcp\node.exe'
$check = Join-Path $dest 'mcp\app\check-local.mjs'
& $node $check $exe --install
if ($LASTEXITCODE -ne 0) { throw 'Check the local RD installation before continuing.' }
```

The helper starts the bundled MCP server, checks all tools, calls `local_status`, and registers RD in the active Codex home. It backs up an existing config before changing it.

If the result says `merge_required`, make a backup of the returned config file. Merge the returned TOML block into its existing Remote Debugger entry. Update only the launch command, arguments, executable path and missing timeouts. Preserve unrelated settings, tool permissions and other environment entries. Avoid duplicate tables. Never print the rest of the configuration.

Verify the saved configuration points to these files. Run the same command without `--install` to confirm the tool count and local PC name. Leave remote devices disconnected unless already connected. Report the installed versions, verification result and backup location. If Codex still has the old tool list, explain that a restart is needed to pick up the changes.
