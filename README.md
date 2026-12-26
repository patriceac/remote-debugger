# Remote Debugger

Remote Debugger provides remote support on Windows and Android over a local network, a direct internet connection, or a private relay. On Windows, **Give control** opens the receiving agent and **Take control** opens the controller. The Windows app also includes a JSON command-line interface.

The [Android app](docs/ANDROID.md) can control Windows and Android devices and receive support while sharing its screen. Files, diagnostics, and administrator tools are available when controlling Windows.

New Windows installations are receivers. An existing controller must approve the device identity. Controllers also require a separate administrator or mobile authorization. The private network uses a different signing key on every device.

The command path is **Codex → local controller CLI → encrypted connection → remote agent → Windows application**. GUI buttons and the CLI use the same controller implementation and remote operations. Optional internet support uses outbound WebSockets on port 443 through a private Cloudflare relay, with the existing endpoint authentication and encryption inside that connection. See [internet setup](docs/INTERNET.md).

Screen sharing uses DXGI capture on supported single displays and tries hardware H.264 encoding before software H.264/JPEG. Rotated, combined, or unsupported displays retain GDI capture. Unchanged desktops back off quickly and remote input wakes capture immediately. The viewer reuses frame buffers, updates statistics four times per second, and retains five-second resource refresh on direct connections. The first resource sample establishes a baseline; utilization appears with the next sample. MCP uses a persistent worker with fresh target/session checks for every operation.

## Get started

For private support, run `RemoteDebugger-<version>-Private-Setup.exe` in place on Windows and update the enrolled Android app without uninstalling it. Version 0.9.5 reuses the existing device certificates. See [device enrollment and migration](docs/SECURITY_SETUP.md). On your Windows controller, choose **Take control**, select the device and click **Connect**.

An approved private receiver stays available when Windows users switch accounts. A local administrator can enable **Give control → All Windows users** so approved Windows PCs can control the screen, access files and run diagnostics and commands with the permissions of whoever is signed in. Each user sees a connection notice and can choose **End support** from the notice or the tray.

With **All Windows users** off, another Windows user can approve screen, keyboard and mouse sharing only. That approval applies to the same controller during the current sign-in. Ending support locally, locking Windows or switching users clears it.

On Windows 0.9.39 and later, **Update all** asks each available, outdated PC to check the private feed immediately. Enrolled PCs install the latest signed publication. Older enrolled receivers show **Waiting for auto-update** until they pick up this capability on their regular schedule. PCs awaiting enrollment still use the direct transfer.

Starting with Windows 0.9.41, the support service can enroll an approved PC for automatic updates using its existing private receiver identity, even before sign-in or while another Windows user is signed in. Support permissions stay the same.

When another account is locked, an approved Windows controller can reach only the sign-in screen. After unlock, Remote Debugger checks the active account and its sharing permissions before granting desktop access.

The updater checks the private feed every 12 hours, including before sign-in. The next check time survives restarts and early manual checks. Installation waits for active support sessions to end. Removing a PC from the roster revokes its feed access.

After a clean signed Windows build, run `./scripts/Publish-WindowsRelease.ps1 -Deploy` to publish the release alongside the existing Android assets. Run `RemoteDebugger.exe cli updater-status` on an authorized Windows controller to check per-device versions, hashes, states and report times. Publish a higher version for a forward fix. Ordinary releases leave the updater itself unchanged.

Windows 0.9.40 upgrades earlier 1.0.x updaters to 1.0.6 after the installer or automatic update commits. The updater runs in Windows background mode and waits at least ten minutes after service startup before automatic checks. Local recovery and manual checks can run immediately. Installation records both verified files after the swap. Connections and update checks reuse the protected record across restarts. A missing record or changed file triggers a fresh hash. Installation and rollback still verify the files directly.

Build with .NET SDK 8 on Windows:

```powershell
./scripts/Initialize-Signing.ps1
./scripts/Build.ps1 -Sign
```

For a normal desktop installation, run `artifacts/installer/RemoteDebugger-<version>-Setup.exe`. It requests administrator approval, installs the single application beneath `Program Files\RemoteDebugger`, creates a machine Start menu shortcut, and includes its own uninstaller. It removes any legacy per-user installation beneath `%LOCALAPPDATA%\Programs\Remote Debugger` during setup. The portable `artifacts/release/RemoteDebugger.exe` remains available when no installation is wanted. Both forms include the .NET runtime. See [the quick start](docs/GETTING_STARTED.md) for pairing and daily use, and [the CLI reference](docs/CLI.md) for Codex automation. The app and installer select French, English or Spanish from the Windows display language, with English as the fallback. Use **Language** at the bottom of the sidebar to choose **System default**, **English**, **Français** or **Español**. Changes apply immediately without interrupting support and are saved for future launches. Regional variants such as French Canadian and Mexican Spanish are supported. Numbers and dates keep the user’s Windows regional formats.

Without a private internet profile, LAN mode uses a six-digit pairing code that rotates every five minutes. Both modes open the live desktop when the authenticated receiver is ready, even across different builds. Connection and live-frame indicators remain visible throughout support. See [the validation record](docs/VALIDATION.md) for completed test evidence; planned cases are listed separately in [the acceptance matrix](docs/ACCEPTANCE_MATRIX.md).

Features include adaptive encrypted H.264/JPEG desktop streaming (up to 30 fps, unchanged images suppressed), fresh screenshots, keyboard/mouse events, UI Automation controls, file browsing, resumable binary uploads and downloads with progress, cancellation and SHA-256 verification, application launch/stop/restart and binary identity, timestamped CPU/RAM/process/volume samples, network/services/event diagnostics, bounded commands, real native debugger attachment with breakpoint evidence, minidumps, and intervention history.

The support workflow adds connected-session text clipboard sharing, 30 days of automatic local incident reports, confirmed controller restart/shutdown actions, and copy-only file/folder drag-and-drop between Explorer and both the Files pane and remote viewer. Restart preflight explains whether manual Windows sign-in is expected, with an optional one-use sign-in for eligible local accounts and a cancellable one-hour reconnect wait. See [support workflow requirements and acceptance](docs/SUPPORT_WORKFLOW.md) for scope and verification status.

The focused viewer captures Windows shortcuts remotely. **Ctrl+Alt+F12** or **Ctrl+Shift+F12** releases the keyboard and exits full screen. The full-screen bar overlays the desktop and hides one second after the pointer leaves; move to the top edge to reveal its exit button. Input and clipboard choices are saved per device. **Ctrl+Alt+Del** and **Full screen** sit at the right of the viewer toolbar. **Ctrl+Alt+Del** uses the installed administrator support service; the protected Windows security screen still requires handling on the remote device. Direct LAN/WAN sessions refresh processes and CPU/memory/disk/GPU charts every five seconds; economy mode applies only to relay screen streams.

Connections prefer LAN, then a saved WAN address, then a temporary router mapping if the receiving PC has [automatic WAN](docs/INTERNET.md#automatic-wan-on-a-windows-pc) enabled. The private relay remains available when direct access fails. A saved hostname or IPv4 address can include a port (default TCP 45832). Failed routes have a cooldown and are reconsidered when the network changes. An unchanged desktop reduces capture polling and still responds to a fresh-frame request after a connection interruption.

The interactive agent uses the logged-in user's session. Initial setup automatically requests Windows elevation and installs an automatic Windows service for Private-network rules, administrator operations, elevated-window input, and silent signed updates. Once the device has been approved, enabled receiving access also works before Windows sign-in, including the sign-in screen, keyboard and mouse. At sign-in, the service routes support to the active user’s desktop according to that account’s permissions. No Windows password or automatic Windows sign-in is required. See [installation and publisher enrollment](docs/INSTALLATION.md).

Only one desktop instance runs per Windows user session. Launching the app again restores the existing window, including from the system tray, and preserves its workspace and language. The guard applies across portable and installed copies. CLI commands and service helpers can still run alongside the desktop app.

Closing either window keeps the application and connection in the system tray. Restoring the controller resumes its live view automatically. **End support** immediately revokes the current session; an agent remains available with a new invitation or code. Controllers keep their chosen receiving setting. A lost connection has a ten-minute reconnect grace period before that session expires. Use **Quit** in the tray menu to exit immediately.

The available-device, process and file tables remember their column widths and order separately. Drag a header to reorder it, drag its edge to resize it, or double-click an edge to fit its contents. Preferences survive restarting and use logical widths so changing display scaling preserves the layout.

Saved devices support **Wake settings** and **Wake** on the Connection page, including
local broadcasts, a configured router destination, or an authenticated awake helper
on a remote LAN. See [Wake-on-LAN](docs/WAKE_ON_LAN.md) for setup and network requirements.

## Development

Codex can use [MCP tools](docs/MCP.md) to inspect the local RD client, switch views and end a specific support session, including an interrupted one. It can also run Windows diagnostics and use screenshots, gestures, typing and navigation on an Android phone already sharing its screen. Local incident reports remain available after disconnection.
The stdio adapter wraps the signed CLI with target binding, bounded requests,
structured errors and image results. Build it with `./scripts/Build-Mcp.ps1`.

```powershell
./scripts/Test-Unit.ps1
./scripts/Build.ps1 -IncludeLab -Sign
./scripts/Package.ps1
./scripts/Build-Installer.ps1 -Sign
```

To build and install without setup prompts, use `./scripts/Build-Installer.ps1 -Sign -Install -Unattended`. Silent setup starts the installed program in the current user's system tray when it finishes. Without `-Unattended`, `-Install` opens the normal wizard; omitting `-Install` only builds the installer. Windows administrator elevation is still required. The packaged installer also accepts `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /LOG`; see the [installer command-line options](https://jrsoftware.org/ishelp/topic_setupcmdline.htm).

See [architecture and security](docs/ARCHITECTURE.md), [interface languages](docs/LOCALIZATION.md), [CLI contract](docs/CLI.md), and [test evidence](docs/VALIDATION.md). Application binaries and integration test scripts must run through the configured Hyper-V SYSTEM broker, not on the physical development host. Unit tests exercise logic and isolated control bindings without launching the application.

Local session logs, diagnostic captures, signing keys, and build outputs are excluded from the repository.
