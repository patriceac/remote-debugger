using System.Diagnostics;
using System.Security.AccessControl;
using System.Security.Principal;
using System.ServiceProcess;
using Microsoft.Win32;

namespace RemoteDebugger;

// The installer and the independent updater register exactly this one broker.
internal static class SupportServiceRegistration
{
    internal const string Name = "RemoteDebuggerSupport";
    private static string Image(string file) => $"\"{Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "RemoteDebugger", "Support", file)}\"";
    internal static string Command => Image("RemoteDebugger.Support.exe") + " --platform-service";

    // Installation capability only. The broker still authenticates the running SCM process.
    internal static bool HasStandby
    {
        get
        {
#if RD_NATIVE_DESKTOP
            return NativeServiceControl.HasStandby;
#else
            using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\RemoteDebuggerStandby");
            return key != null && key.GetValue("Type") is int type && type == (int)ServiceType.Win32OwnProcess &&
                string.Equals(key.GetValue("ObjectName", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string,
                    "LocalSystem", StringComparison.OrdinalIgnoreCase) &&
                string.Equals(key.GetValue("ImagePath", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string,
                    Image("RemoteDebugger.Standby.exe"), StringComparison.OrdinalIgnoreCase);
#endif
        }
    }

    internal static bool SupportsStandby(string? comments) => comments == "RemoteDebugger.Windows.standby-v1";

    internal static void Configure(string registeredUserSid)
    {
        string sid = new SecurityIdentifier(registeredUserSid).Value;
#if RD_NATIVE_DESKTOP
        NativeServiceControl.Configure(sid);
#else
        string start = HasStandby ? "demand" : "auto";
        var create = RunSc(false, "create", Name, "type=", "own", "binPath=", Command, "start=", start, "obj=", "LocalSystem", "DisplayName=", "Remote Debugger support");
        if (create.ExitCode != 0 && !create.Stdout.Contains("1073", StringComparison.Ordinal) && !create.Stderr.Contains("1073", StringComparison.Ordinal))
            throw new InvalidOperationException("Windows could not create the support service: " + create.Stderr + create.Stdout);
        RunSc(true, "config", Name, "type=", "own", "binPath=", Command, "start=", start, "obj=", "LocalSystem", "DisplayName=", "Remote Debugger support");
        RunSc(true, "description", Name, "Remote Debugger signed-out support, desktop handoff, maintenance, and transactional updates.");
        RunSc(true, "sidtype", Name, "unrestricted");
        RunSc(true, "failure", Name, "reset=", "86400", "actions=", "restart/5000/restart/15000//");
        // Registered desktop user may query and demand-start the broker, but may
        // not stop, reconfigure, delete, or change its security descriptor.
        string fullControl = "CCDCLCSWRPWPDTLOCRSDRCWDWO";
        string sddl = $"D:(A;;{fullControl};;;SY)(A;;{fullControl};;;BA)(A;;CCLCRPRC;;;{sid})(A;;CCLC;;;IU)";
        RunSc(true, "sdset", Name, sddl);
#endif
    }

    internal static (int ExitCode, string Stdout, string Stderr) RunSc(bool required, params string[] arguments)
    {
        var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "sc.exe"))
        {
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            CreateNoWindow = true
        };
        foreach (string argument in arguments) start.ArgumentList.Add(argument);
        using var process = Process.Start(start) ?? throw new IOException("Service Control Manager command did not start.");
        string stdout = process.StandardOutput.ReadToEnd();
        string stderr = process.StandardError.ReadToEnd();
        process.WaitForExit();
        if (required && process.ExitCode != 0)
            throw new InvalidOperationException($"Service Control Manager rejected '{arguments[0]}': {stderr}{stdout}");
        return (process.ExitCode, stdout, stderr);
    }

    internal static void SecureDirectory(string path, string userSid, bool allowUserRead)
    {
        Directory.CreateDirectory(path);
        var security = new DirectorySecurity();
        security.SetAccessRuleProtection(true, false);
        const InheritanceFlags inheritance = InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit;
        security.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null), FileSystemRights.FullControl, inheritance, PropagationFlags.None, AccessControlType.Allow));
        security.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null), FileSystemRights.FullControl, inheritance, PropagationFlags.None, AccessControlType.Allow));
        if (allowUserRead)
            security.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(userSid), FileSystemRights.ReadAndExecute, inheritance, PropagationFlags.None, AccessControlType.Allow));
        new DirectoryInfo(path).SetAccessControl(security);
    }
}
