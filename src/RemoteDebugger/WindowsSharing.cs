using System.Diagnostics;
using System.Security.Principal;
using Microsoft.Win32;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
#else
using Forms = System.Windows.Forms;
#endif

namespace RemoteDebugger;

// Only the installed, elevated local app writes the decision. A new receiver
// identity or a different private network needs its own administrator approval.
internal static class WindowsSharing
{
    private const string Key = @"SOFTWARE\RemoteDebugger";
    private const string Value = "AllWindowsUsers";
    internal static bool Installed => string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase);

#if RD_NATIVE_DESKTOP
    // Keep uninstall independent of the desktop slot. The installer may
    // already have removed it before clearing the machine preferences.
    private static class Consent
    {
        internal delegate int Bind(byte[] input, nuint length, [Out] byte[] scope);
        internal delegate int Read([MarshalAs(UnmanagedType.LPWStr)] string scope, int length);
        internal delegate int Administrator();
        internal delegate int Prompt(int enable);
        internal delegate int Decide([MarshalAs(UnmanagedType.LPWStr)] string scope, int length, int choice,
            Administrator administrator, Prompt prompt);
        internal static readonly Bind Scope = NativeFrames.Export<Bind>("rd_sharing_scope");
        internal static readonly Read Enabled = NativeFrames.Export<Read>("rd_sharing_enabled");
        internal static readonly Decide Confirm = NativeFrames.Export<Decide>("rd_sharing_confirm");
    }

    internal static string? Scope(InternetSettings? profile, string? device)
    {
        if (profile is not { IsProtected: true } || device == null) return null;
        var fields = JsonSerializer.SerializeToUtf8Bytes(new[] { profile.RelayUrl, profile.SecurityId, profile.GroupId, device });
        byte[] scope = new byte[64];
        return Consent.Scope(fields, (nuint)fields.Length, scope) == 1 ? Encoding.ASCII.GetString(scope) : null;
    }

    internal static bool Enabled(string? scope) => scope != null && Consent.Enabled(scope, scope.Length) == 1;
#else
    internal static string? Scope(InternetSettings? profile, string? device) =>
        profile is { IsProtected: true } && AgentServer.ValidPrivateIdentity(device)
            ? Safety.Hash($"{profile.RelayUrl}/{profile.SecurityId}/{profile.GroupId}/{device}") : null;

    internal static bool Matches(string? scope, object? saved) =>
        AgentServer.ValidPrivateIdentity(scope) && saved is string approved && approved == scope;

    internal static bool Enabled(string? scope)
    {
        if (!AgentServer.ValidPrivateIdentity(scope)) return false;
        try
        {
            using var key = Registry.LocalMachine.OpenSubKey(Key);
            return Matches(scope, key?.GetValue(Value));
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.SecurityException) { return false; }
    }
#endif

    internal static void Clear(bool uninstall = false)
    {
        using var key = Registry.LocalMachine.OpenSubKey(Key, writable: true);
        key?.DeleteValue(Value, throwOnMissingValue: false);
        if (uninstall) key?.DeleteValue("RuntimeCache", throwOnMissingValue: false);
    }

    internal static async Task ChangeAsync(string scope, bool enable)
    {
        if (!Installed || !AgentServer.ValidPrivateIdentity(scope)) throw new UnauthorizedAccessException();
        var start = new ProcessStartInfo(SupportPlatformPaths.ApplicationExecutable)
        {
            UseShellExecute = true, Verb = "runas", WorkingDirectory = SupportPlatformPaths.ProductDirectory,
            ArgumentList = { "--windows-sharing", scope, enable ? "on" : "off", System.Globalization.CultureInfo.CurrentUICulture.Name }
        };
        using var process = Process.Start(start) ?? throw new IOException();
        await process.WaitForExitAsync();
        if (process.ExitCode is not (0 or 1)) throw new IOException();
    }

    internal static int Confirm(string scope, string choice, string language)
    {
#if RD_NATIVE_DESKTOP
        static int Administrator()
        {
            try
            {
                using var user = WindowsIdentity.GetCurrent();
                return Environment.UserInteractive && !user.IsSystem && Native.IsElevated() ? 1 : 0;
            }
            catch { return 0; }
        }
        int Prompt(int enable)
        {
            try
            {
                UiCulture.Initialize(language);
                return NativeSessionNotice.ConfirmSharing(UiText.Get(enable == 1 ? "WindowsSharingConfirm" : "WindowsSharingDisable"),
                    "Remote Debugger — " + UiText.Get("WindowsSharing")) ? 1 : 0;
            }
            catch { return -1; }
        }
        return Consent.Confirm(scope, scope.Length, choice switch { "on" => 1, "off" => 0, _ => -1 }, Administrator, Prompt);
#else
        using var self = Process.GetCurrentProcess();
        using var user = WindowsIdentity.GetCurrent();
        bool Local() => self.SessionId > 0 && InteractiveProcessLauncher.ActiveConsoleSessionId == self.SessionId &&
            InteractiveProcessLauncher.SessionLocked(self.SessionId) == false && DesktopCapture.UserDesktopIsActive;
        if (!Installed || !Environment.UserInteractive || !Native.IsElevated() || user.IsSystem || !Local() ||
            !AgentServer.ValidPrivateIdentity(scope) || choice is not ("on" or "off")) return 3;
        try
        {
            UiCulture.Initialize(language);
            bool enable = choice == "on";
            if (Forms.MessageBox.Show(UiText.Get(enable ? "WindowsSharingConfirm" : "WindowsSharingDisable"),
                "Remote Debugger — " + UiText.Get("WindowsSharing"), Forms.MessageBoxButtons.YesNo,
                Forms.MessageBoxIcon.Question, Forms.MessageBoxDefaultButton.Button2) != Forms.DialogResult.Yes) return 1;
            if (!Local()) return 3;
            if (enable)
            {
                using var key = Registry.LocalMachine.CreateSubKey(Key);
                key.SetValue(Value, scope, RegistryValueKind.String);
            }
            else if (Enabled(scope)) Clear();
            return 0;
        }
        catch (Exception) { return 2; }
#endif
    }
}
