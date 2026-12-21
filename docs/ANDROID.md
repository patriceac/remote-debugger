# Remote Debugger for Android

Remote Debugger uses Android 13 or later. Android can control authorized Windows or Android devices over LAN, a saved WAN address, or the private relay. It can also receive support from enrolled Windows or Android controllers. Use Remote Debugger 0.6.40 or later on a Windows receiver and 0.6.45 or later on both devices for an Android receiver.

Remote Debugger follows your preferred Android language and falls back to English
(United States) when no preferred language is supported. To select English
(United States) or French (France), open **Android Settings → Apps → Remote Debugger → Language**.

## Set up the phone

Choose **Add a phone** on the Windows Connection screen or on the approved
Android controller's Devices screen. Use **Share installer** if the other phone
needs the app. Its owner can open the link or scan the installer QR with the
regular camera. The download is valid once for 15 minutes. It contains no
controller activation file and grants no network access.

Open Remote Debugger on the receiving phone. Either enter its six digits on the
controller within five minutes, or choose **Scan QR code** inside Remote Debugger
and scan the controller's pairing QR within one minute. Use the digits if the
Google scanner is unavailable. Check that the four verification digits agree and
select **Confirm pairing** on the controller that started the request.

The phone can now receive support from both approved controllers on the same
private network. Allow notifications and enable touch control if needed.
Enrollment never starts screen capture. The owner approves each new share.
Windows grants last 90 days. A phone-issued grant ends when the issuing
controller's current authorization expires. Pair again to renew.

## Manual setup and controller activation

The installer for the approved controller can include a device-bound activation
file unlocked by passphrase. **Settings** also supports manual provisioning.

1. Install the signed Android APK. In Remote Debugger, open **Settings** and
   choose **Create enrollment request**. Copy that request directly from your
   phone to your enrolled Windows controller.
2. On that same Windows account, run the signed Windows release:

   ```powershell
   RemoteDebugger.exe cli mobile-enroll --role receiver --request RemoteDebugger.rdphone-request --file RemoteDebugger.rdphone
   ```

3. Copy the resulting access file back to the phone and choose **Settings**
   then **Import phone access**. A receiver enrollment enables incoming support
   with the private relay. On an activated controller, tap **Refresh** in **Devices** to find devices with
   support enabled. The blue spinner shows while the search runs. The access file can supply saved
   connection addresses. The private relay determines which devices appear, including offline
   devices. Removing a device on either controller unpairs it across the group and ends support.
   Update all devices to 0.9.4 or later. Even direct private sessions require an online access check.
   A removed phone needs a new approved pairing to receive support and a new administrator
   grant to act as a controller.
   Tap **⋮ → Wake** on an offline device to open its saved
   Wake on LAN settings. Use the pairing code for a LAN-only Windows device or
   the private support ID when entering a private device's address manually.

The access file is signed by the Windows controller and encrypted to the
phone's enrollment key. Android Keystore protects the phone's support key
and saved credentials.

## Approve a controller phone

Export the enrollment request on the intended phone. Save the SHA-256 digest of
the request's base64-decoded `publicKey` in
`%LOCALAPPDATA%\RemoteDebugger-build\mobile-controller.sha256`. The two release
scripts use that single fingerprint. Set the same fingerprint in the relay
binding `MOBILE_CONTROLLER_KEY_SHA256`. A release or relay without an approved
fingerprint rejects mobile controller connections. Windows controller credentials
retain their usual verification.

Build the Windows controller with the approved fingerprint. Use that release to
issue the activation file, then pass the existing activation passphrase through
standard input using a masked prompt.

```powershell
Read-Host 'Activation passphrase' -MaskInput | ./RemoteDebugger.exe cli mobile-enroll --role controller --request RemoteDebugger.rdphone-request --file controller-activation.rdphone
```

Bundle the encrypted file by placing it in
`%LOCALAPPDATA%\RemoteDebugger-build\controller-activation.rdphone` before building
the Android release. Alternatively, import the encrypted activation file on the
approved phone. Renew it after 90 days. Re-enrolling after a phone reset requires
approving its new key and delivering releases with the new fingerprint.

Update the Windows and Android receivers to enforce the policy on LAN, WAN and
relay connections. Updating restarts each receiver and drops in-memory mobile
sessions. The new receivers and relay reject legacy mobile controller
credentials. An updating Android phone retains valid relay access for receiving
and clears saved controller sessions from its legacy enrollment. Unapproved
mobile signing keys are removed from Android Keystore during this migration.

## Use the controller

- Tap an online device in **Devices** to connect. Enter a pairing code if asked.
  The phone remembers verified PCs after disconnect, even while the PC renews
  its relay invitation. Open **⋮** for the WAN address, removal, or **Wake**
  on an offline PC with saved Wake-on-LAN settings.
  In a Windows session, pinch to zoom, drag one finger to pan the view,
  or tap **Fit** to see the entire desktop. Swipe up or down with two
  fingers to scroll the window where the swipe starts. Tap to click
  directly under your finger, tap twice to double-click, or press and
  hold to right-click at that spot.
  Tap the Windows text area, then open **Keyboard**. The zoomed view
  pans to keep that spot visible. The phone's keyboard sends text, swipe
  typing, and voice dictation directly to the focused Windows app. Slide
  on the keyboard's spacebar to move the Windows caret left or right.
  To paste text from your phone, tap the destination on Windows and choose
  **Paste**. The phone sends Ctrl+V once Windows confirms the clipboard update.
  Tap the expand icon beside **Pause** for full screen. Returning from **Files**
  or **Tools** restores the zoom and position for that display.
- The status under the device name shows **LAN**, **WAN** or **Relay**. In the
  viewer it follows the actual screen stream. Input stays off while the viewer
  waits for video or recovers from an interruption. **Relay → WAN** appears for three
  seconds when the stream switches, then the status reads **Connected · WAN**.
  Android tries LAN and the saved **WAN address** first. If both fail, the
  phone can request a temporary port from a paired PC with [automatic WAN](INTERNET.md#automatic-wan-on-a-windows-pc)
  enabled. Without a saved or mapped address, it still tries the PC’s reported
  public IPv4 address on TCP 45832. The phone keeps the relay until it decodes a direct screen frame
  from the same verified device. It never saves an automatically reported address.
- **Files** opens the Windows workspace. **Back** retraces the folders you opened.
  Use **Select** to download several files or folders into one Android location.
  **Upload** accepts a file or a folder. Folder transfers require Windows
  Remote Debugger 0.8.2 or newer. Files are verified with SHA-256.
- **Tools** shows system, process, network, service and event diagnostics,
  support history, connection details, and Wake-on-LAN. Choose **Show raw JSON**
  below a summary to inspect the full response. Wake can send from
  the phone or from an already connected Windows device.
- **Pause** disconnects temporarily. Tap the device again to resume within its
  reconnect window. **End** revokes the session. Back returns from Files or Tools
  to the viewer, then to Devices with the current session still available.
  If the connection drops before the remote device confirms, the phone tells
  you when the action only completed locally. A requested lock still needs confirmation.
- With a 0.6.65 or newer receiver, open **More → Lock screen now** to lock the
  remote device. **Lock on disconnect** is off by default and remembered separately
  for each device. When enabled, a padlock appears on **Pause** and both
  **Pause** and **End** ask for confirmation before locking.
  Switching apps pauses the viewer and input. Neither that nor a network outage
  sends a lock request. If the receiver cannot confirm locking, the app warns you.
  Android requires touch control and may stop screen sharing when locked.

## Receive support on a phone

Remote Debugger offers the touch-control guide on the receive screen after enrollment. Choose
**Open Accessibility**, turn on **Remote Debugger touch control**, and
return to the app to confirm setup. Choose **Later** to continue. The guide
returns on later visits if touch control is off on a phone set up to
receive support. You can also open it from **Receive support**.

For initial setup, open **Devices → Receive support** on the phone.
Allow notifications so you can see the active connection and stop it.
While waiting, nobody can see the screen. Once connected, a green dot
and the controller name appear at the bottom of **Devices**.

After setup, open Remote Debugger on the phone. An enrolled Windows or
Android controller can select the phone from **Take control** or
**Devices**. Approve Android's screen-sharing prompt when it appears.
The phone shows the connected controller and a notification with
**Stop sharing**. Either Stop sharing action ends the connection. Android's
screen-sharing indicator can also stop it. Leaving the app closes reception
while the phone is idle. An active session can continue across apps and ends
when the Remote Debugger task is closed.

When you control a phone from Windows, drags follow the mouse while you
hold the button. The phone streams up to 30 fps using hardware H.264
when available, with JPEG as a fallback. Quality adapts to the connection.
Windows remembers **Economy mode** for each device. On a relay connection
it limits the stream to 3 fps and lowers the data budget. Direct connections
use the normal budget, even when you leave Economy mode on.

On mobile data, the phone can also open a direct connection back to the
controlling Windows PC. After pairing, automatic WAN uses the PC's temporary
mapping and a one-use ticket for each connection. Windows checks the phone's
certificate before using the connection. The relay remains available if
the direct connection fails. Screen sharing still requires Android approval.

Receiving uses the existing private setup unlocked by the desktop setup
password. Each controller proves possession of its enrolled key over TLS
and completes the same private pairing exchange as desktop support. An
Android controller's enrollment must belong to this private network. The
setup password itself is used to unlock the desktop profile locally.

When controlling a phone from another phone, use taps and multi-finger
gestures on the remote screen. Swipe inward from a screen edge for Back,
up from the bottom for Home or hold for Overview, and down from the top
for Notifications. Two fingers from the top open Quick settings. The
viewer toolbar also offers Back, Home and Tasks. Open **More → Input** for
Notifications and Quick settings. Use the expand icon beside **Pause** to
hide the toolbar and the collapse icon to restore it.

The controllers first try a Wi-Fi route. On a relay connection they look
up the phone's public IPv4 address, then try the phone directly on TCP
45832. Routers that block incoming traffic may need a port mapping. The
private relay can carry the connection when direct access is unavailable.

## Update over the internet

**Settings** shows the installed version and the result of the signed update
check. **Relay economy mode** limits relay video to 3 fps.

Starting with 0.6.64, opening the enrolled app checks the private relay for a
newer release. No connection to a PC is required. The phone checks the download
against the published SHA-256, package name, version and installed signing
certificate. Versions before 0.6.78 ask you to confirm the update. Starting
with 0.6.78, Remote Debugger installs its own updates silently when Android
allows it. If Android asks, allow installs from Remote Debugger and confirm
the update. End any active or paused support session and reopen the app to
retry. Updating in place preserves enrollment.

## Build a signed APK

Run `./scripts/Build-Android.ps1` with Android SDK 36, Build Tools 36.0.0,
and a JDK supported by Gradle 8.11.1. The script reuses the release keystore
under `%LOCALAPPDATA%\RemoteDebugger-build\android-signing` and produces the
signed APK under `artifacts/android`. Keep that keystore to sign updates to
the installed app.

Android and Windows share the version in `Directory.Build.props`. Change it once.
With Wrangler authenticated and relay dependencies installed, build the release
in this order.

```powershell
./scripts/Build.ps1 -Sign
./scripts/Build-Android.ps1
./scripts/Build-Installer.ps1 -Sign
./scripts/Build-Android.ps1 -Publish
```

Packaging checks the actual Windows and Android versions. Publication also
requires the matching signed Windows installer. Keep the three ignored files
in `relay/android-release` for subsequent deployments. Only the download link
can fetch the clean receiver build. The private update feed stays authenticated.

Before installing an update, check the receiving device for a reserved session,
even if the phone is on its home screen. Use **End** on the
phone, or **End support** on the device if it is waiting for that phone to
reconnect. Wait until the device is ready for support, then update the APK and
connect again. The update preserves phone enrollment.
