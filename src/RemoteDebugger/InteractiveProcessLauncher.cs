using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace RemoteDebugger;

internal static class InteractiveProcessLauncher
{
    private const uint TokenAllAccess = 0x000F01FF;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const int SecurityImpersonation = 2;
    private const int TokenPrimary = 1;

    public static int Start(int sessionId, string expectedUserSid, string executable, IReadOnlyList<string> arguments, string workingDirectory)
        => StartCore(sessionId, expectedUserSid, executable, arguments, workingDirectory, false);

    internal static int StartInputHelper(int sessionId, string expectedUserSid, string pipeName) =>
        StartCore(sessionId, expectedUserSid, SupportPlatformPaths.ServiceExecutable, ["--input-helper", pipeName], SupportPlatformPaths.InstallDirectory, true);

    internal static uint ActiveConsoleSessionId => WTSGetActiveConsoleSessionId();

    internal static (int Id, string? UserSid) ConsoleSession()
    {
#if RD_NATIVE_DESKTOP
        if (SupportService.UsingNativeBroker) return NativeConsole.Read();
#endif
        uint session = WTSGetActiveConsoleSessionId();
        if (session == uint.MaxValue || session == 0) return (0, null);
        if (!WTSQueryUserToken(session, out var token))
        {
            int error = Marshal.GetLastWin32Error();
            if (error == 1008) return (checked((int)session), null); // ERROR_NO_TOKEN at the sign-in screen.
            throw new Win32Exception(error, "Cannot determine the console user.");
        }
        using (token)
        using (var identity = new WindowsIdentity(token.DangerousGetHandle()))
            return (checked((int)session), identity.User?.Value ?? throw new UnauthorizedAccessException("Console user identity unavailable."));
    }

    // Fixed Windows actions requested through the service still use the console user's own token.
    internal static T AsConsoleUser<T>(VerifiedProcessIdentity desktop, Func<T> action)
    {
        if (desktop.SessionId <= 0 || !WTSQueryUserToken((uint)desktop.SessionId, out var token))
            throw new UnauthorizedAccessException("No signed-in Windows user.");
        using (token)
        using (var user = new WindowsIdentity(token.DangerousGetHandle()))
        {
            if (user.IsSystem || user.User?.Value != desktop.UserSid || !IsConsoleUnlocked(desktop.SessionId, desktop.UserSid))
                throw new UnauthorizedAccessException("The Windows desktop changed.");
            return WindowsIdentity.RunImpersonated(token, action);
        }
    }

    internal static bool IsConsoleUnlocked(int expectedSession, string expectedUserSid)
    {
        try
        {
            var console = ConsoleSession();
            return console.Id > 0 && console.Id == expectedSession && console.UserSid == expectedUserSid &&
                SessionLocked(console.Id) == false && WTSGetActiveConsoleSessionId() == console.Id;
        }
        catch (Exception ex) when (ex is Win32Exception or UnauthorizedAccessException) { return false; }
    }

    internal static bool? SessionLocked(int sessionId)
    {
#if RD_NATIVE_DESKTOP
        if (SupportService.UsingNativeBroker) return NativeConsole.Locked(sessionId) switch { 0 => false, 1 => true, _ => null };
#endif
        if (!WTSQuerySessionInformationW(IntPtr.Zero, sessionId, 25 /* WTSSessionInfoEx */, out var info, out uint bytes)) return null;
        try
        {
            // WTSINFOEX.Data is aligned to eight bytes by the LARGE_INTEGER fields in its union.
            if (bytes < 20 || Marshal.ReadInt32(info) != 1 || Marshal.ReadInt32(info, 8) != sessionId ||
                Marshal.ReadInt32(info, 12) != 0 /* WTSActive */) return null;
            return Marshal.ReadInt32(info, 16) switch { 0 => true, 1 => false, _ => null };
        }
        finally { WTSFreeMemory(info); }
    }

    internal static int StartUnattendedAgent(int sessionId, IReadOnlyList<string> arguments)
    {
        using var identity = WindowsIdentity.GetCurrent();
        if (!identity.IsSystem || sessionId <= 0) throw new UnauthorizedAccessException("Only the support service can start the signed-out agent.");
        if (!DuplicateTokenEx(identity.AccessToken, TokenAllAccess, IntPtr.Zero, SecurityImpersonation, TokenPrimary, out var token))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        using (token)
        {
            if (!SetTokenInformation(token, 12, ref sessionId, sizeof(int))) throw new Win32Exception(Marshal.GetLastWin32Error());
            if (!CreateEnvironmentBlock(out IntPtr environment, token, false)) throw new Win32Exception(Marshal.GetLastWin32Error());
            try
            {
                var startup = new StartupInfo { Size = Marshal.SizeOf<StartupInfo>(), Desktop = "winsta0\\default" };
                string executable = SupportPlatformPaths.ApplicationExecutable;
                var command = new StringBuilder(string.Join(" ", new[] { Quote(executable) }.Concat(arguments.Select(Quote))));
                if (!CreateProcessAsUser(token, executable, command, IntPtr.Zero, IntPtr.Zero, false, CreateUnicodeEnvironment,
                    environment, SupportPlatformPaths.ProductDirectory, ref startup, out var process))
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot start the signed-out desktop agent.");
                try { return checked((int)process.ProcessId); }
                finally { CloseHandle(process.Thread); CloseHandle(process.Process); }
            }
            finally { DestroyEnvironmentBlock(environment); }
        }
    }

    private static int StartCore(int sessionId, string expectedUserSid, string executable, IReadOnlyList<string> arguments, string workingDirectory, bool inputHelper)
    {
        if (sessionId <= 0) throw new ArgumentException("An interactive session is required.");
        if (!WTSQueryUserToken((uint)sessionId, out var sessionToken)) throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot obtain the original interactive user token.");
        using (sessionToken)
        {
            using var identity = new WindowsIdentity(sessionToken.DangerousGetHandle());
            if (!string.Equals(identity.User?.Value, expectedUserSid, StringComparison.OrdinalIgnoreCase))
                throw new UnauthorizedAccessException("Interactive session user changed during update.");
            if (arguments is ["--user-software", _] && (inputHelper || !UserSoftware.StandardUser(identity)))
                throw new UnauthorizedAccessException("Software installation requires an unelevated interactive token.");
            using var serviceIdentity = WindowsIdentity.GetCurrent();
            if (inputHelper && !serviceIdentity.IsSystem) throw new UnauthorizedAccessException("Only the provisioned service can launch interactive input.");
            if (!DuplicateTokenEx(inputHelper ? serviceIdentity.AccessToken : sessionToken, TokenAllAccess, IntPtr.Zero, SecurityImpersonation, TokenPrimary, out var primary))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot duplicate the interactive user token.");
            using (primary)
            {
                if (inputHelper && !SetTokenInformation(primary, 12, ref sessionId, sizeof(int)))
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot bind input to the authorized desktop session.");
                if (!CreateEnvironmentBlock(out IntPtr environment, primary, false))
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot create the interactive user environment.");
                try
                {
                    var startup = new StartupInfo { Size = Marshal.SizeOf<StartupInfo>(), Desktop = "winsta0\\default" };
                    string command = string.Join(" ", new[] { Quote(executable) }.Concat(arguments.Select(Quote)));
                    var mutableCommand = new StringBuilder(command);
                    if (!CreateProcessAsUser(primary, executable, mutableCommand, IntPtr.Zero, IntPtr.Zero, false, CreateUnicodeEnvironment, environment, workingDirectory, ref startup, out var process))
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot relaunch Remote Debugger in the original interactive session.");
                    try { return checked((int)process.ProcessId); }
                    finally { CloseHandle(process.Thread); CloseHandle(process.Process); }
                }
                finally { DestroyEnvironmentBlock(environment); }
            }
        }
    }

    private static string Quote(string argument)
    {
        if (argument.Length != 0 && !argument.Any(character => char.IsWhiteSpace(character) || character == '"')) return argument;
        var value = new StringBuilder("\"");
        int slashes = 0;
        foreach (char character in argument)
        {
            if (character == '\\') { slashes++; continue; }
            if (character == '"') value.Append('\\', slashes * 2 + 1).Append(character);
            else value.Append('\\', slashes).Append(character);
            slashes = 0;
        }
        return value.Append('\\', slashes * 2).Append('"').ToString();
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfo
    {
        public int Size;
        public string? Reserved;
        public string? Desktop;
        public string? Title;
        public int X;
        public int Y;
        public int XSize;
        public int YSize;
        public int XCountChars;
        public int YCountChars;
        public int FillAttribute;
        public int Flags;
        public short ShowWindow;
        public short Reserved2;
        public IntPtr ReservedPointer;
        public IntPtr StandardInput;
        public IntPtr StandardOutput;
        public IntPtr StandardError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation
    {
        public IntPtr Process;
        public IntPtr Thread;
        public uint ProcessId;
        public uint ThreadId;
    }

    [DllImport("wtsapi32.dll", SetLastError = true)]
    private static extern bool WTSQueryUserToken(uint sessionId, out SafeAccessTokenHandle token);

    [DllImport("wtsapi32.dll", ExactSpelling = true)]
    private static extern bool WTSQuerySessionInformationW(IntPtr server, int session, int kind, out IntPtr buffer, out uint bytes);

    [DllImport("wtsapi32.dll")]
    private static extern void WTSFreeMemory(IntPtr buffer);

    [DllImport("kernel32.dll")]
    private static extern uint WTSGetActiveConsoleSessionId();

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool DuplicateTokenEx(SafeAccessTokenHandle existing, uint desiredAccess, IntPtr attributes, int impersonationLevel, int tokenType, out SafeAccessTokenHandle token);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool SetTokenInformation(SafeAccessTokenHandle token, int informationClass, ref int information, int length);

    [DllImport("userenv.dll", SetLastError = true)]
    private static extern bool CreateEnvironmentBlock(out IntPtr environment, SafeAccessTokenHandle token, bool inherit);

    [DllImport("userenv.dll", SetLastError = true)]
    private static extern bool DestroyEnvironmentBlock(IntPtr environment);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcessAsUser(SafeAccessTokenHandle token, string applicationName, StringBuilder commandLine, IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint creationFlags, IntPtr environment, string currentDirectory, ref StartupInfo startupInfo, out ProcessInformation processInformation);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
}
