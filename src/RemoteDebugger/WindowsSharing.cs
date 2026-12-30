using System.Diagnostics;
using System.Security.Principal;
using Microsoft.Win32;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// Only the installed, elevated local app writes the decision. A new receiver
// identity or a different private network needs its own administrator approval.
internal static class WindowsSharing
{
    private const string Key = @"SOFTWARE\RemoteDebugger";
    private const string Value = "AllWindowsUsers";
    internal static bool Installed => string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase);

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
#if RD_NATIVE_DESKTOP
            if (!NativeSessionNotice.ConfirmSharing(UiText.Get(enable ? "WindowsSharingConfirm" : "WindowsSharingDisable"),
                "Remote Debugger — " + UiText.Get("WindowsSharing"))) return 1;
#else
            if (Forms.MessageBox.Show(UiText.Get(enable ? "WindowsSharingConfirm" : "WindowsSharingDisable"),
                "Remote Debugger — " + UiText.Get("WindowsSharing"), Forms.MessageBoxButtons.YesNo,
                Forms.MessageBoxIcon.Question, Forms.MessageBoxDefaultButton.Button2) != Forms.DialogResult.Yes) return 1;
#endif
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
    }
}
