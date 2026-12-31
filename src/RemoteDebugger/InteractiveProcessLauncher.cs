using System.ComponentModel;
#if RD_NATIVE_DESKTOP
using System.Runtime.ExceptionServices;
using System.Text.Json;
#else
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
#endif
using System.Security.Principal;
using System.Text;

namespace RemoteDebugger;

internal static class InteractiveProcessLauncher
{
#if RD_NATIVE_DESKTOP
    private delegate uint ActiveCall();
    private delegate int UnlockedCall(int session, byte[] sid, nuint length);
    private delegate int Borrow(nint token);
    private delegate int ScopeCall(int session, byte[] sid, nuint length, Borrow apply);
    private delegate int StartCall(byte[] request, nuint length, out int processId);

    internal static uint ActiveConsoleSessionId =>
        NativeConsoleIdentity.Call<ActiveCall, uint>("rd_console_active", read => read());

    internal static (int Id, string? UserSid) ConsoleSession() => NativeConsoleIdentity.Read();

    internal static bool? SessionLocked(int sessionId) =>
        NativeConsoleIdentity.Locked(sessionId) switch { 0 => false, 1 => true, _ => null };

    internal static bool IsConsoleUnlocked(int expectedSession, string expectedUserSid)
    {
        if (expectedSession <= 0 || string.IsNullOrEmpty(expectedUserSid)) return false;
        byte[] sid = Encoding.UTF8.GetBytes(expectedUserSid);
        return NativeConsoleIdentity.Call<UnlockedCall, int>("rd_console_unlocked",
            check => check(expectedSession, sid, (nuint)sid.Length)) == 1;
    }

    // Only the verified service lends a console token. WindowsIdentity duplicates
    // it and restores the managed execution context before the callback returns.
    internal static T AsConsoleUser<T>(VerifiedProcessIdentity desktop, Func<T> action)
    {
        if (!SupportService.UsingNativeBroker) throw new UnauthorizedAccessException();
        var run = NativeSupportBroker.Export<ScopeCall>("rd_console_scope");
        var sid = Encoding.UTF8.GetBytes(desktop.UserSid);
        ExceptionDispatchInfo? failure = null;
        T result = default!;
        int Apply(nint token)
        {
            try
            {
                using var identity = new WindowsIdentity(token);
                result = WindowsIdentity.RunImpersonated(identity.AccessToken, action);
                return 1;
            }
            catch (Exception ex) { failure = ExceptionDispatchInfo.Capture(ex); return 0; }
        }
        int status = run(desktop.SessionId, sid, (nuint)sid.Length, Apply);
        failure?.Throw();
        if (status != 1) throw new UnauthorizedAccessException("The Windows desktop changed.");
        return result;
    }

    internal static int StartUnattendedAgent(int sessionId, IReadOnlyList<string> arguments)
    {
        if (!SupportService.UsingNativeBroker) throw new UnauthorizedAccessException();
        return Launch(NativeSupportBroker.Export<StartCall>("rd_service_desktop"), sessionId, "", arguments, "");
    }

    public static int Start(int sessionId, string expectedUserSid, string executable, IReadOnlyList<string> arguments, string workingDirectory)
    {
        if (sessionId <= 0) throw new ArgumentException("An interactive session is required.");
        if (!string.Equals(executable, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
            throw new UnauthorizedAccessException("Interactive image changed.");
        return NativeConsoleIdentity.Call<StartCall, int>("rd_console_start",
            start => Launch(start, sessionId, expectedUserSid, arguments, workingDirectory));
    }

    private static int Launch(StartCall start, int session, string sid, IReadOnlyList<string> arguments, string workingDirectory)
    {
        byte[] payload = JsonSerializer.SerializeToUtf8Bytes(new { session, sid, arguments, workingDirectory });
        try
        {
            int error = start(payload, (nuint)payload.Length, out int pid);
            if (error == 5) throw new UnauthorizedAccessException("Interactive session access denied.");
            if (error != 0) throw new Win32Exception(error);
            return pid;
        }
        finally { System.Security.Cryptography.CryptographicOperations.ZeroMemory(payload); }
    }
#else
    private const uint TokenAllAccess = 0x000F01FF;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const int SecurityImpersonation = 2;
    private const int TokenPrimary = 1;

    internal static uint ActiveConsoleSessionId => WTSGetActiveConsoleSessionId();

    internal static (int Id, string? UserSid) ConsoleSession()
    {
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

    public static int Start(int sessionId, string expectedUserSid, string executable, IReadOnlyList<string> arguments, string workingDirectory)
    {
        if (sessionId <= 0) throw new ArgumentException("An interactive session is required.");
        if (!WTSQueryUserToken((uint)sessionId, out var sessionToken)) throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot obtain the original interactive user token.");
        using (sessionToken)
        {
            using var identity = new WindowsIdentity(sessionToken.DangerousGetHandle());
            if (!string.Equals(identity.User?.Value, expectedUserSid, StringComparison.OrdinalIgnoreCase))
                throw new UnauthorizedAccessException("Interactive session user changed during update.");
            if (arguments is ["--user-software", _] && !UserSoftware.StandardUser(identity))
                throw new UnauthorizedAccessException("Software installation requires an unelevated interactive token.");
            if (!DuplicateTokenEx(sessionToken, TokenAllAccess, IntPtr.Zero, SecurityImpersonation, TokenPrimary, out var primary))
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Cannot duplicate the interactive user token.");
            using (primary)
            {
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
#endif
}
