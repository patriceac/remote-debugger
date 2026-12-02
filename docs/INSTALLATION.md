# Installation, signing, and updates

## Desktop installer

`RemoteDebugger-<version>-Setup.exe` is a machine-wide installer. It requests
administrator approval and writes the single application beneath
`%ProgramFiles%\RemoteDebugger`, creates a machine Start menu shortcut, and
registers a machine uninstaller. It removes the legacy per-user installation
from `%LOCALAPPDATA%\Programs\Remote Debugger` if one is present. It also
creates a shortcut in the initiating user's Windows Startup folder, so the app
starts in the system tray when that user signs in after boot. Use the tray icon
to open its window. Configured agents remain available for authorized support. Setup
provisions the protected local broker using the installer's administrator approval.
The Start
menu shortcut opens the window normally. The installed app launches at medium
integrity after the administrator-owned setup completes. The portable single
executable remains supported and behaves the same way.

The installation directory is fixed; unsupported `/DIR` overrides are rejected
before files are installed. User migration, profile import and startup integration
run as the initiating user even when another administrator supplies credentials.
`build-info.json` records the source commit, whether local changes were present,
and the signed application SHA-256.

From 0.5.22, setup rejects an older candidate before stopping the installed app or
replacing its files. Same-version reinstall preserves enrollment and the receiving
preference. Original-user helper provisioning also supports a standard user whose
UAC prompt is approved with a different administrator account.

The personal `RemoteDebugger-<version>-Private-Setup.exe` also embeds the private
encrypted internet setup file. Installation stages ciphertext for a one-time
passphrase unlock in the app, then deletes the temporary extraction. Silent
installation also waits for unlock at the first normal launch. Reinstalling
the same unlocked profile preserves remembered access. The passphrase is never
an installer argument. See [security setup](SECURITY_SETUP.md).

When an encrypted `RemoteDebugger-Admin.rdadmin` credential is supplied to the
builder, the installer also offers **Authorize device updates**. Its initial check
state reflects the current Windows user's saved update administrator access. Checking it requires
the admin password at launch when access is not already present; unchecking it removes
that user's existing admin credential. Preserve this personal installer for recovery
after reinstalling Windows.

Without successful controller enrollment, **Take control** is disabled. Agents have
**Support enabled** permanently ON. Controllers default OFF and can enable receiving
support explicitly; this one permission includes administrator operations.

The desktop installer owns the Program Files application. Choosing **Enable
support** after installation uses the provisioned broker for Private/LocalSubnet
firewall rules without another UAC prompt. Re-running the installer closes the
running agent, removes any legacy per-user package, updates the Program Files
application, and refreshes the protected broker. Remote signed updates and
administrator maintenance through the broker remain silent after setup.

Build the installer after producing a signed Release:

```powershell
./scripts/Build-Installer.ps1 -Sign
```

The default private build reads `%LOCALAPPDATA%\RemoteDebugger\RemoteDebugger-Protected.rdrelay`,
created by the app's Security window. Use `-InternetProfilePath PATH` for another
encrypted profile, or `-WithoutInternetProfile` to build the distributable
installer without credentials. A missing, invalid or plaintext requested
profile fails the build.
The executable and publisher signing key are unchanged by profile embedding.
Run `scripts/Test-InternetInstaller.ps1` after publishing the acceptance Lab to
verify automatic configuration and first-launch relay registration in Hyper-V.

Inno Setup must be installed or its compiler path supplied with
`-CompilerPath`. Uninstalling the machine package removes its application files
and machine Start menu shortcut, registered user's Startup shortcut, support
service, firewall rules and protected service state. Personal setup and diagnostic
data are preserved. Uninstall refuses to interrupt an active executable replacement
or its health verification; finish or cancel that update first.

The 0.4.13 broker adds a signed input helper in the authorized interactive session
for elevated windows such as Task Manager. From 0.5.5, the agent prepares it at startup
while receiving support is enabled and keeps it ready until disabled or quit.
Each remote input request still requires an authorized support session. Secure Windows desktops
inside a signed-in user session remain unavailable and report an input permission error. An agent-only update
does not replace a pre-0.4.13 broker: run the current installer once on those agents
to enable the new capability. Normal desktop input remains available meanwhile.

## Support before Windows sign-in

From 0.6.0, `RemoteDebuggerSupport` starts automatically with Windows and remains
running after sign-out. After the private setup has been unlocked once and receiving
support is enabled, it starts a protected SYSTEM agent in the signed-out console
session. The existing enrolled-controller authentication and device certificate
protect screen viewing, keyboard/mouse input, files, diagnostics and signed updates.
The Windows sign-in screen can be controlled remotely; Windows credentials are
entered into Windows normally and are not saved by this feature.

At sign-in, the background agent releases its listener and the service starts the
original tray application as the registered user. Its workspace, settings and shared
mouse behavior are retained. An active sign-in-screen connection is handed over once,
with a bounded grant tied to the same device certificate and executable. An
ordinary launch still requires normal pairing. Signing out or rebooting requires
connecting again with the existing private setup. The public six-digit-code mode
remains interactive, since nobody can share a new code before signing in.

The controller's receiving-support setting applies to both states. Quitting the tray
application still exits it for the current signed-in session. The service only starts
the background agent while the console has no signed-in user. Locked or elevated
desktops inside an existing user session retain their current behavior. Broker
replacement after a remote application update is deferred until the interactive
agent returns; compatible unattended support remains available meanwhile.

Receiving credentials are encrypted for SYSTEM in a protected ProgramData directory;
controller private keys are never copied there. On already-provisioned 0.5.40 agents,
the normal signed application update also refreshes the service and synchronizes the
unlocked setup automatically. It preserves the device identity, remembered private
access, settings and original user's unelevated tray application, without another
agent-side setup, passphrase or UAC prompt. Expect a brief reconnect during replacement.

Install the new release on the controller first. Its existing automatic updater handles
known direct LAN/WAN agents when they are available and no support session is active.
Relay-only agents retain the existing connection/manual-update workflow; they are not
automatically updated through relay. Fresh or unprovisioned agents still require initial
administrator-approved setup and private-profile unlock. Uninstall removes the service
and its protected state.

Remote Debugger runs the visible support agent in the signed-in user's desktop.
Silent administrator maintenance and protected executable replacement use a
local privileged broker provisioned by the machine installer with its initial
Windows administrator approval (or deployed by an administrator). A fresh
unelevated portable copy cannot grant itself administrator rights without that
prior setup.

## Publisher identity

The release executable is Authenticode signed. The broker enrolls the publisher
identity during the initial authorized setup and checks it again before accepting
replacement binaries. The distributed `.cer` contains a public certificate only.
It is not a password, private key, or a general grant of access to a device.

The repository includes tooling for a local publisher identity. This certificate
is not issued by a public certificate authority. Initial Windows approval and
publisher enrollment remain necessary on each receiving device. No build script
installs a trust root on the development device.

```powershell
./scripts/Initialize-Signing.ps1
./scripts/Build.ps1 -IncludeLab -Sign
./scripts/Package.ps1
```

The private PFX and its DPAPI-protected password remain beneath
`%LOCALAPPDATA%\RemoteDebugger-build\signing`, restricted to the current Windows
account. They are never included in the package or committed to Git. Back up that
identity securely if continued releases should be accepted by already-enrolled
devices. The initialization script refuses to replace an incomplete existing identity
automatically. Losing or changing the signing identity requires explicit publisher
re-enrollment on receiving devices.

## Session and update order

The controlling device is authoritative for the application binary. Pairing establishes
an authenticated relationship before any update transfer. Each connection uses the
SHA-256 of the executable actually running on the controller, not just a displayed
version label. Live screen/input and normal support operations require matching
agent and controller executable hashes.

If those hashes differ, the controller transfers its signed executable over one
authenticated resumable channel, acknowledging each 512 KiB chunk. The agent
stages and verifies it, and the broker performs a recoverable replacement. Only an
enrolled update administrator can install a strictly newer release. Downgrades and
different builds with the same version are rejected; update the controller first.

A planned update creates a short-lived, protected reconnect grant tied to the
paired session and the permitted executable identities. That grant allows the
restarted agent to resume without another code. Ordinary launches require new
pairing. Successful update confirmation removes the temporary grant. A failed
update must retain or restore a usable prior executable and report failure; a
rolled-back agent may not become live against a mismatched controller.

## Acceptance builds

After building the final signed Release, build real signed variants for isolated
upgrade, downgrade, and same-version/different-build tests:

```powershell
./scripts/Build-UpdateFixtures.ps1
```

These variants use the same production source and publisher. They do not add an
updater bypass. They are test artifacts, excluded from the distribution and Git.
Application tests run through the Hyper-V broker; build and pure unit-test tools
may run on the development host. See `ACCEPTANCE_MATRIX.md` for the required proof
and `VALIDATION.md` for the scope actually established by completed runs.
