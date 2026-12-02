# Remote Debugger for Android

The Android controller connects directly to authorized Windows PCs over LAN,
a saved WAN address, or the private relay. Use Android 13 or later and
Remote Debugger 0.6.40 or later on the receiving PC. The relay needs the
matching Worker release for phone discovery and connections.

## Set up the phone

1. Install the signed Android APK. In Remote Debugger, open **Settings** and
   choose **Create enrollment request**. Copy that request directly from your
   phone to your enrolled Windows controller.
2. On that same Windows account, run the signed Windows release:

   ```powershell
   RemoteDebugger.exe cli mobile-enroll --request RemoteDebugger.rdphone-request --file RemoteDebugger.rdphone
   ```

3. Copy the resulting access file back to the phone and choose **Settings**
   then **Import phone access**. Refresh **Computers** to find PCs with
   support enabled. Use the Windows pairing code for a LAN-only PC or the
   private support ID when entering a private PC's address manually.

The access file is signed by the Windows controller and encrypted to the
phone's enrollment key. Android Keystore protects the phone's support key
and saved credentials. The Windows administrator signing key stays on the
Windows controller. Phone authorization lasts 90 days. Repeat enrollment
to renew it.

## Use the controller

- **Screen** opens the live JPEG stream. Pinch to zoom and drag with two
  fingers to pan. Slide one finger to move the cursor and the view follows
  it at the edges. Tap to click, hold to right-click, or tap twice to
  double-click. To select an area, move the cursor to a corner, tap once,
  then immediately touch again and drag. Lift to release the selection.
  Click the Windows text area, then open **Keyboard**. The zoomed view
  pans to keep that spot visible. **Live** sends input as you type.
  **Compose** accepts swipe typing and voice dictation from the phone's
  keyboard. Edit the draft on the phone and tap **Send** to type it into
  the focused Windows app. The toolbar also offers keyboard shortcuts,
  monitor selection, screenshots, and manual clipboard sharing.
- **Files** browses the Windows workspace or a folder you enter. Uploads and
  downloads verify SHA-256. Select the same source and destination again
  to retry a paused transfer. Android's system picker controls where files
  are read and saved.
- **Tools** shows system, process, network, service and event diagnostics,
  support history, connection details, and Wake-on-LAN. Wake can send from
  the phone or from an already connected Windows PC.
- **Disconnect** pauses the session. Reconnect from **Computers** within
  the Windows agent's reconnect grace period. **End support** revokes the
  session immediately. Leaving the app pauses the screen and input.

The phone acts as a controller for a signed-in Windows desktop. Windows
continues to provide receiving mode, fleet and platform updates, native
debugger attachment and dumps, administrator command execution, and
restart and Windows sign-in recovery.

## Build a signed APK

Run `./scripts/Build-Android.ps1` with Android SDK 36, Build Tools 36.0.0,
and a JDK supported by Gradle 8.11.1. The script reuses the release keystore
under `%LOCALAPPDATA%\RemoteDebugger-build\android-signing` and produces the
signed APK under `artifacts/android`. Keep that keystore to sign updates to
the installed app.

Before installing an update, check the receiving PC for a reserved session,
even if the phone is on its home screen. Use **Tools → End support** on the
phone, or **End support** on the PC if it is waiting for that phone to
reconnect. Wait until the PC is ready for support, then update the APK and
connect again. The update preserves phone enrollment.
