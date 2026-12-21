# Internet support

Discovery queries LAN and the private relay together and prefers LAN results for the same certificate identity. Starting or resuming a protected session requires an online authorization check with the private relay, even on LAN or WAN. Direct session traffic still travels between the two devices. Connectivity prefers LAN, a saved WAN address, then a temporary mapping if enabled. HTTPS/WebSockets relay on port 443 remains the fallback. RPC, screen, input, updates and file transfers share the same pinned connection policy. Failed direct endpoints have a two-minute cooldown. Relay connections are reconsidered for direct routing once a minute and after network changes. Existing streams switch at their next safe connection boundary. No VPN, port forwarding or incoming firewall rule is required for relay use.

## Set up your devices

1. Run `RemoteDebugger-<version>-Private-Setup.exe` on Windows. The installer contains the signed relay address and public group identifiers.
2. Upgrade existing members in place. For new devices, follow [device enrollment](SECURITY_SETUP.md). Each device keeps its own TLS key and signs requests to Cloudflare.
3. Choose **Take control**, select the device and click **Connect**. Only approved controllers may read the directory, grant access or initiate support.

The installer also starts the app in the system tray when you sign in to Windows. Open it from the tray to enable support or take control. A normal Start menu launch opens the window immediately.

The private installer contains no controller credentials. Network settings are stored under the Windows account using DPAPI. The Windows administrator recovery file is separate.

Routing IDs remain internal and change between support sessions. **End support** revokes the current session. An agent becomes available with a new invitation. Switching a controller's **Support enabled** OFF removes its availability and blocks incoming access, including updates. Transient relay failures reconnect with backoff while the existing session grace period applies. If local support is provisioned, the agent also prepares its LAN listener and firewall rule.

`--loopback-only` disables internet registration. Importing a network setup file grants neither controller authority nor Windows administrator rights; the installed support helper still requires Windows provisioning.

### Automatic WAN on a Windows PC

Automatic WAN is on by default. Run this command on the receiving PC to check the setting. Use `off` to disable it or `on` to enable it again. The setting persists across updates.

```powershell
& "$env:ProgramFiles\RemoteDebugger\RemoteDebugger.exe" cli auto-wan status
```

After pairing through the relay, a Windows or Android controller can request a temporary route. The installed Windows support service checks that the active adapter uses the Private profile and limits the TCP 45832 exception to the registered app, local address and controller IPv4 observed by the relay. The PC requests a short lease using PCP, NAT-PMP or UPnP IGD. The controller checks the device identity on the assigned port and keeps the address out of saved settings.

Pausing, losing the session, disabling automatic WAN or ending support closes the exception and releases the router lease. If the gateway is unreachable, the lease expires. Public networks, missing IPv4 information, unsupported routers, upstream NAT or failed authentication can prevent direct access. The relay still works when automatic WAN is disabled. The installed app, support service and relay must all support automatic WAN.

### Manual direct WAN access

Select a device under **Take control**, enter its **WAN address (optional)** and click **Save**. `bedros.hd.free.fr` uses TCP 45832 and `bedros.hd.free.fr:55001` uses TCP 55001. Clear and save to remove this override. This controller remembers the setting by device certificate, including after restart or connection failure, and shares it with CLI/fleet connections. Relay discovery still supplies current private session invitations outside the LAN.

Reserve the receiving device's LAN IP and forward its fixed **external TCP port** to that device's **TCP 45832**. Several devices sharing a public IP need distinct external ports (55001 → device A:45832, 55002 → device B:45832). Enter the external port in the app. UDP 45833 is LAN discovery only. The app's permanent Windows firewall rules allow only `LocalSubnet`. A manual route needs an inbound TCP 45832 rule for the app permitting the intended remote source. Saving a WAN address does not change router or firewall rules. TLS pinning and private pairing apply on every route.

## CLI

```powershell
RemoteDebugger.exe cli internet-import --file RemoteDebugger-Internet.rdrelay
RemoteDebugger.exe cli discover
RemoteDebugger.exe cli pair --host RD-0123-4567-89AB-CDEF
```

Private pairing requests a one-use ticket for the verified receiver certificate. The relay checks both devices and the controller role. The developer CLI exposes internal routing IDs for scripting; the GUI uses device names. LAN-only pairing still reads a code from standard input. `--data-root DIRECTORY` selects a settings directory for import, discovery and pairing. After pairing, the controller probes the authenticated agent's direct candidates and stores the selected endpoint alongside the relay fallback. The existing `sync`, `call`, `stream`, upload, and download commands use the protected saved connection automatically.

## Relay deployment

The `relay/` directory contains a Cloudflare Worker, one SQLite-backed Durable Object per invitation, and a private directory. Live discovery checks up to 32 recent routing IDs. Deploy into a Workers Free account. It needs no KV, R2, domain purchase, or paid plan enablement.

The protected Cloudflare relay maintains the authoritative list of devices for each private group at `/v1/roster`. It stores the name, platform, receiver certificate fingerprint and registration time. An authenticated controller replaces its cached membership after each successful sync, including when the list is empty. Each controller hides itself and checks availability separately. Connection routes and wake settings stay local.

Removal closes relay channels and revokes discovery, open invitations and session tickets. Controllers refresh the visible list about every 20 seconds. Active direct sessions recheck authorization about every 10 seconds. Loss of connectivity expires their short lease without erasing enrollment.

The relay records revoked fingerprints and mobile grant cutoffs. Returning a removed Android device to the group requires new approval. On upgrade, the directory imports the original approved phone key once. An explicit Windows pairing approval selects the new phone, binding its signing key, receiver fingerprint and grant expiry. Replacing the controller invalidates its outstanding mobile tickets. Only a fresh Windows approval can restore its controller role.

See [the migration procedure](SECURITY_SETUP.md) for the one-time directory check and the Android transition release. Deploy the Worker and signed APKs together using [the Android release procedure](ANDROID.md#build-a-signed-apk).

## Security and operating limits

The relay carries opaque inner TLS records. Each private connection uses a single-use ticket bound to both approved certificate fingerprints and the controller role. The receiver redeems the ticket before completing the pairing exchange. LAN-only six-digit codes cannot authorize a private session.

The relay limits an invitation to twelve concurrent request/stream channels, binary messages to 64 KiB and each channel to 16 MiB per second. Pending channels expire. WebSocket hibernation keeps idle connections inexpensive; payloads are never written to Durable Object storage. Discovery results are privately cached for up to five seconds and ended registrations are removed. Free-tier limits apply to the whole Cloudflare account. Requests can fail when that day's free quota is exhausted. Registered device count alone does not guarantee free operation: measure actual session duration and stream traffic.

Heartbeats reuse an authenticated channel while retaining the five-second interval and fifteen-second loss detection. Established TLS writes are combined into bounded WebSocket messages and flushed at protocol boundaries. Updates negotiate binary chunks, retaining base64 compatibility with older agents. Sustained relay failures use randomized exponential retry delays capped at five minutes. Normal minimization and hiding to the tray pause screen traffic without ending support. The enabled-by-default **Economy mode** option limits relay viewing to 1280 pixels wide at up to 3 FPS; direct LAN/WAN viewing retains its normal settings. Turn the option off for full relay viewing quality.

## Validation

Run `scripts/Test-Unit.ps1` and the Worker tests before building. `scripts/Build.ps1 -IncludeLab -Sign` produces the release and acceptance Lab. `scripts/Test-Internet.ps1` requests the broker's `InternetOnly` network and tests the actual release GUI and CLI through the deployed service: discovery by name, unapproved identity rejection, code-free connection, endpoint pinning, live desktop, file integrity, and revocation. Its private profile and release executable are separate immutable read-only inputs. The automated transport fixture explicitly enables support with `--enable-support`; `scripts/Test-InternetInstaller.ps1 -Demo` exercises the normal activation button with the user handling Windows approval. Tests never fall back to host execution or another network profile.

Two product processes in one isolated guest exercise the public relay path; this does not constitute a two-site ISP or corporate-proxy compatibility test.

For a user-operated host-to-VM demo, `scripts/Test-InternetInstaller.ps1 -Demo -LeaveRunning` validates tray startup and records the live connection, then leaves it available until the client exits or the broker's two-hour execution deadline. The running demo is live application evidence, not a completed cleanup qualification.
