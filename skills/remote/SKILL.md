---
name: remote
description: "Use Remote Debugger MCP to connect to a requested Windows PC or Android phone and support the authorized session."
---

# Remote

Use the signed Release Windows client for authorized support over a direct connection or the relay.

## Connect when requested

- Call `local_status` first. Use its local `targetId` for local tools. Keep an existing session with the requested device. Never switch or end another session to connect.
- If the controller is idle and the user explicitly requested a connection or reconnection, call `local_devices`. Match exactly one device by name and platform (`windows` or `android`). Pass its opaque `deviceId` and the local `targetId` to `local_connect` once. Windows connections require controller 0.9.14 or later. Android requires the owner's screen-sharing approval.
- Check the returned controller state and device. After any interruption recheck `local_status` without replaying the action. If no device is connected and no connection was requested, report that and stop.

## Identify the device

Prefer the `remote-debugger` MCP tools when available. Before remote actions call `remote_status`,
confirm the device and platform, and pass the returned remote `targetId` to subsequent remote tools.
Inspect the session again after a target change.

## Android

- When `data.platform` is `android`, use `remote_screenshot` before and after each action. If `data.inputAllowed` is false, stay in view-only mode. Only the phone owner can enable Remote Debugger touch control in Accessibility.
- Use `remote_android_tap` (600 ms for a long press), `remote_android_swipe` or `remote_android_gesture` with the latest `geometry.layoutId`. Scale image coordinates by `geometry.width / encodedWidth` and `geometry.height / encodedHeight`, rounding down. Take a new screenshot after rotation.
- Use `remote_android_key` for navigation and editing. Verify focus before `remote_android_text`. Android input is not deduplicated. After a timeout or rejection, check the screen and never replay input automatically.
- Stay within the approved sharing session. The remaining diagnostics, commands and transfers are for Windows.

## Windows

Use the typed diagnostics, `remote_run`, `remote_screenshot`, and file-transfer
tools within the authorized task. Preserve the returned request `id`; reuse it as
`requestId` only for an uncertain command retry in the same session. A target change
requires fresh inspection. Check `data.ready` before proceeding. Compatible Windows
versions can differ. If the receiver requires synchronization, leave that to the operator
in the app and avoid CLI operations that could trigger an update.

For these operations without MCP, prefer `cli connected --request` with the same
`targetId` workflow. Use the ordinary CLI below for capabilities MCP does not expose.

Start with `status` to verify the connected machine, then use `system`, `processes`, and, when visual evidence helps, a fresh `cli screenshot`. For an application, use `process.info` to record its actual path, hash, and version before acting. If `status` cannot confirm the connected machine, stop instead of choosing or connecting to another target.

Send structured operations through `cli call --request <file>` (or `--request -` for UTF-8 JSON on standard input). Give consequential requests a UUID `id` and retain the returned JSON. A remote action is successful only when both `ok` is true and any returned `data.exitCode` is zero.

## Make scoped changes safely

- Keep actions within the user's stated support goal. `command` launches a named executable with explicit arguments; it does not imply shell access. Use a bounded operation timeout.
- Upload only the requested artifact to a versioned workspace path. Confirm the returned SHA-256 or `file.info` before launching it. Use `cli download` for logs or results; it verifies SHA-256 before replacing the local destination.
- Prefer `ui.inspect` before `ui.click`, and use a fresh screenshot/returned geometry before pointer input. Secure desktops, Ctrl+Alt+Delete, clipboard, and audio are outside Remote Debugger control.
- Use `debug.attach` for bounded native event evidence and `debug.dump` for a minidump. Symbol/source-level debugging requires an explicitly installed external debugger.
- `maintenance.session` can run administrator-level work only when `maintenance.status` reports it available and the receiving owner has enabled **Admin maintenance**. Require explicit user authorization. If it is disabled or unavailable, report that and stop; do not run `platform-provision`, re-enable maintenance, or use elevation merely to avoid a failed normal operation.

## Retry and finish deliberately

For a dropped Windows connection or timeout, inspect the session. Retry an uncertain operation only with the same request ID in the same authenticated session while the same agent process remains alive. If the user requests a new connection, follow the connection steps above and verify the new target. Never replay an uncertain operation across sessions. Preserve remote errors and messages for the operator.

Leave the session available when further support is expected. Send `session.disconnect` only when the user asks to disconnect the current session; send `session.end` only when the user asks to end assistance, because it revokes access and stops maintenance. Disconnection or termination must leave the Remote Debugger application running and available for a new connection; there is no automatic-exit countdown.
