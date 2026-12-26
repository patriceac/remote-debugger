# Local MCP tools

The adapter runs on the controlling device over stdio and invokes the signed Release
CLI's persistent `connected --worker` process. Local controls use the desktop's
existing same-user activation pipe. Both ends check the Windows session and
executable path. Remote operations use the existing authenticated client, verified
transfers, and the active Windows account or provisioned administrator broker.

Remote tools require an enrolled controller and an active support session. Each worker request rechecks local controller authority. Windows receivers need **Support enabled**. Android users approve [screen sharing](ANDROID.md#receive-support-on-a-phone) on the phone.

Building the adapter requires Node 20+. Use the same signed Windows release for
the viewer and the CLI. Check `data.ready` for Windows support.
Connect through Remote Debugger before using remote action tools.
Local `remote_reports` requires controller version 0.5.0+ and works without a connected device.

## Build and configure

```powershell
./scripts/Build.ps1 -IncludeLab -Sign
./scripts/Build-Mcp.ps1
```

`artifacts/mcp` contains a portable Node runtime and the adapter. Example Codex
configuration (use absolute paths):

```toml
[mcp_servers.remote-debugger]
command = 'D:\Disk\Dev\Remote Debugger\artifacts\mcp\node.exe'
args = ['D:\Disk\Dev\Remote Debugger\artifacts\mcp\app\server.mjs']
startup_timeout_sec = 20
tool_timeout_sec = 330

[mcp_servers.remote-debugger.env]
REMOTE_DEBUGGER_EXE = 'D:\Disk\Dev\Remote Debugger\artifacts\release\RemoteDebugger.exe'
```

Use the same signed executable for the GUI and CLI. The installed
`C:\Program Files\RemoteDebugger\RemoteDebugger.exe` can also be used once updated.
`REMOTE_DEBUGGER_CONNECTION` optionally fixes a local DPAPI-protected profile;
otherwise the adapter uses the GUI's current profile. Restart the MCP server in
Codex settings after configuration changes. See the
[official MCP configuration reference](https://developers.openai.com/codex/mcp/).

## Recover after reinstalling Windows

Give Codex the current **RemoteDebugger-MCP-Install.md** from My Drive → Dev.
It locates the matching ZIP, verifies its checksum and uses the bundled Node runtime
to check the local client before registering it. Windows approval and RD passwords
stay with the user. The recovery ZIP contains no personal Codex configuration.

After MCP changes, run `./scripts/Build-Mcp.ps1` in PowerShell 7. It creates
`RemoteDebugger-MCP-Recovery.zip` and the matching prompt in `artifacts`.
Use `-RecoveryDirectory` for the first copy to an existing private sync folder.
Subsequent builds refresh both files in `%USERPROFILE%\My Drive\Dev` when the
prompt is present there. Verify the two Drive checksums after publishing.

## Workflow

### Local Windows client

These tools work even when Remote Debugger is in the tray or has no connected
device. Windows PC connections require desktop 0.9.14 or later on the enrolled
private controller. Android still requires the owner's screen-sharing approval.

| Tool | Purpose |
| --- | --- |
| `local_status` | Read the running client's view, receiver and controller state, and current controller route. |
| `local_view` | Pass the local `targetId` and a `view` of `restore`, `tray`, `give_control` or `take_control`. |
| `local_devices` | Pass the local `targetId` to list available Windows PCs and Android phones. Each entry has a `name`, `platform`, opaque `deviceId` and `lan` indicator. |
| `local_connect` | Pass the local `targetId` and the selected `deviceId`. The desktop rechecks availability before connecting. It refuses to replace an active controller session or synchronize software. |
| `local_end_support` | End one authorized session using the local `targetId`, `role` (`receiver` or `controller`) and that role's `sessionId`. |

When the user explicitly asks to connect or reconnect to a named PC, follow these steps.

1. Call `local_status`. If the controller is already connected to the requested PC,
   skip to step 4. Leave any other active session in place.
2. With the controller idle, call `local_devices` using the local `targetId`.
   Select exactly one entry matching the requested name and `platform = "windows"`.
3. Call `local_connect` once with that local `targetId` and the listed `deviceId`.
   Check the returned controller state and device. If interrupted, inspect
   `local_status` again before taking any action.
4. Call `remote_status`. Confirm the machine, `data.platform = "windows"` and
   `data.ready = true`. Use its new remote `targetId` for remote actions.

To clear an interrupted incoming session, first check that `data.receiver.state`
is `reconnecting`. Use `data.receiver.sessionId` and role `receiver`. The client
rejects an old ID if the session has reconnected or the desktop has restarted.
Inspect `local_status` again after an error. Never automatically repeat a local action.

### Remote sessions

For remote actions, call `remote_status` first and pass its opaque `targetId` to subsequent tools. Local `remote_reports` works independently.
The CLI reloads the protected profile and checks the session before each action.
The target is bound to the certificate and session token. On Windows it also
includes the agent process, session start time and desktop generation when
available. After a Windows user switch, call `remote_status` again before acting.
Android grants a new token on each sharing approval.

### Android

1. Check that `remote_status` returns `data.platform = "android"`. If
   `data.inputAllowed` is false, screenshots still work. The phone owner can
   enable **Remote Debugger touch control** in Android Accessibility settings.
2. Call `remote_screenshot` with the returned `targetId`. For touch, copy
   `data.geometry.layoutId` and use full phone pixels. If the image is scaled,
   multiply its x coordinate by `geometry.width / encodedWidth` and y by
   `geometry.height / encodedHeight`, then round down. Rotation invalidates the layout.
3. Send one action and check a new screenshot. An `applied` response means
   Android accepted the input. If an action times out, inspect the screen before
   deciding what to do. Android input has no replay protection.

| Tool | Purpose |
| --- | --- |
| `remote_android_tap` | Tap at `x, y`. Set `durationMs` to 600 for a long press. |
| `remote_android_swipe` | Swipe from `x, y` to `endX, endY` over `durationMs` (default 300). |
| `remote_android_gesture` | Send up to ten strokes for multi-finger gestures. Each has a start offset and duration in ms and a list of `[x, y]` points. |
| `remote_android_text` | Insert text into the focused editor. |
| `remote_android_key` | Use Back, Home, Overview, notifications, quick settings or an editing key. |

The phone can stop sharing at any time. Commands, file transfers and process
diagnostics are Windows-only. No USB debugging or ADB is required.

### Shared and Windows tools

| Tool | Purpose |
| --- | --- |
| `remote_reports` | Local 30-day incident summaries/details, available without a connected device |
| `remote_status` | Device, session and Android input permission or Windows readiness and build comparison |
| `remote_system` | CPU, RAM, uptime and storage |
| `remote_processes` | Processes and sampled resource use |
| `remote_process_info` | Actual executable path, hash and version for a PID |
| `remote_file_info` | Remote size, hash and version |
| `remote_screenshot` | JPEG and geometry on either platform. Monitor, width and quality options apply to Windows. |
| `remote_run` | Named executable and argument array run under the Windows permissions available for the active session |
| `remote_upload` | Resumable upload with SHA-256 verification |
| `remote_download` | Verified download before replacing the local destination |

Results include `id`, `targetId`, `machine`, `ok`, `rpcOk`, `exitCode`, `data`,
`error`, and `message` where available. A nonzero or missing command exit code is
an MCP error even when the RPC succeeded. Screenshot bytes appear as image content,
with metadata in the structured result.

`timeoutSeconds` is an overall 1–300 second budget including session checks.
MCP cancellation sends a request-specific cancellation message; closing the adapter also closes the worker input pipe. The CLI cancels work and attempts a
bounded cancellation RPC for a running command. A transport failure may leave an
uncertain outcome. Inspect state, keep the returned ID, and supply the same
`requestId` for an uncertain command retry in the same session. The existing
agent replay cache prevents repeated execution; the adapter never automatically
retries commands. Transfers use existing hash-bound resume state.

Read-only annotations help clients present permissions but do not enforce the
operator's intent. `remote_run` sends `command` to the active Windows desktop
only when the authenticated heartbeat explicitly reports `userCommands: true`.
It then runs with that user's Windows permissions. Otherwise the CLI sends
`maintenance.session`, which requires administrator maintenance and a provisioned
broker. The CLI never retries under a different identity, starts provisioning or
requests UAC. PowerShell and cmd must be named explicitly. Keep commands within
the authorized support task.

## Guarded CLI and tests

`cli connected --request FILE` accepts the usual UTF-8 JSON request envelope,
plus `targetId` for every operation except `status`, `local.status` and `reports`. Use `--request -` for stdin.
The local operations are `local.status`, `local.view`, `local.devices`,
`local.connect` and `local.end_support`.
The adapter sends one JSON line per request to `cli connected --worker`.
Tap, swipe and gesture use `android.touch` with `layoutId` and `strokes`.
Text and key use `android.text` and `android.key`. Windows commands use
`maintenance.session` and transfers take `localPath` and `remotePath`.

The Node unit tests use the SDK's in-memory transport and fake CLI responses.
`ConnectedCliTests` test guards, arguments, cancellation and success rules without
launching an application. `./scripts/Test-Mcp.ps1` uses the Hyper-V SYSTEM broker
in a disconnected VM: real stdio handshake, no-session behavior, confirmed
diagnostics and transfers, and rejection of administrator commands when the
broker is unavailable. A provisioned VM run also verifies that the administrator
broker executes commands as LocalSystem.
