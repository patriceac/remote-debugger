using System.Runtime.InteropServices;
using System.Security.Claims;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;

namespace RemoteDebugger;

internal static class WindowsAdmin
{
    internal const string Required = "An administrator must be signed in and unlocked on the receiving PC.";
    internal static bool IsInstallationTask(string operation) => operation is "maintenance.verifyRD" or "maintenance.repairRD";
    private const int TokenSessionId = 12, TokenElevationType = 18;
    private const int Default = 1, Full = 2, Limited = 3;
    private const string Administrators = "S-1-5-32-544";

    internal static bool CurrentUserIsAdministrator()
    {
        try
        {
            using var user = WindowsIdentity.GetCurrent();
            return IsAdministrator(user);
        }
        catch (Exception) { return false; }
    }

    internal static bool ReceiverIsAdministrator()
    {
        try
        {
            if (UnattendedSupport.IsWorker)
            {
                if (!UnattendedSupport.IsPresence) return false;
                var (session, sid) = InteractiveProcessLauncher.ConsoleSession();
                return sid != null && IsActiveAdministrator(session, sid);
            }
            using var self = System.Diagnostics.Process.GetCurrentProcess();
            return self.SessionId > 0 && InteractiveProcessLauncher.ActiveConsoleSessionId == self.SessionId &&
                InteractiveProcessLauncher.SessionLocked(self.SessionId) == false && CurrentUserIsAdministrator();
        }
        catch (Exception) { return false; }
    }

    // The broker runs as SYSTEM. Only the console user's own token counts.
    internal static bool IsActiveAdministrator(int sessionId, string sid) =>
        IsConsoleAdministrator(sessionId, sid) && InteractiveProcessLauncher.IsConsoleUnlocked(sessionId, sid);

    internal static bool IsConsoleAdministrator(int sessionId, string sid)
    {
        try
        {
            if (sessionId <= 0 || string.IsNullOrEmpty(sid) || sid == UnattendedSupport.SystemSid ||
                InteractiveProcessLauncher.ActiveConsoleSessionId != sessionId ||
                !WTSQueryUserToken((uint)sessionId, out var token)) return false;
            using (token)
            using (var user = new WindowsIdentity(token.DangerousGetHandle()))
                return user.User?.Value == sid && Read(token, TokenSessionId) == sessionId &&
                    IsAdministrator(user) && InteractiveProcessLauncher.ActiveConsoleSessionId == sessionId;
        }
        catch (Exception) { return false; }
    }

    private static bool IsAdministrator(WindowsIdentity user)
    {
        if (user.User == null || user.IsSystem || user.IsAnonymous || !user.IsAuthenticated) return false;
        int type = Read(user.AccessToken, TokenElevationType);
        bool member = new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator);
        // UAC's filtered desktop token marks Administrators as deny-only. A deny-only
        // SID by itself must never authorize an ordinary restricted token.
        return HasAdminRole(type, member, type == Limited &&
            user.UserClaims.Any(c => c.Type == ClaimTypes.DenyOnlySid && c.Value == Administrators));
    }

    internal static bool HasAdminRole(int type, bool member, bool denyOnly)
    {
#if RD_NATIVE_DESKTOP
        if (SupportService.UsingNativeBroker) return NativeSupportBroker.IsAdmin(type, member, denyOnly);
        if (NativeStandby.Installed) return NativeMaintenanceState.IsAdmin(type, member, denyOnly);
#endif
        return type switch
        {
            Default or Full => member && !denyOnly,
            Limited => !member && denyOnly,
            _ => false
        };
    }

    private static int Read(SafeAccessTokenHandle token, int field) =>
        GetTokenInformation(token, field, out int value, sizeof(int), out int length) && length == sizeof(int) ? value : -1;

    [DllImport("advapi32.dll", ExactSpelling = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int field, out int value, int size, out int length);

    [DllImport("wtsapi32.dll", ExactSpelling = true)]
    private static extern bool WTSQueryUserToken(uint sessionId, out SafeAccessTokenHandle token);
}
