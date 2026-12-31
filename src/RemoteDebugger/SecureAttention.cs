using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32;

namespace RemoteDebugger;

internal static class SecureAttention
{
#if RD_NATIVE_DESKTOP
    private enum Step { Read = 1, Begin, Send, Restore }
    private delegate int Apply(Step step);
    private delegate int Request(int system, Apply apply);
    private static readonly Request Dispatch = NativeSupportBroker.Export<Request>("rd_attention_request");

    internal static void Send(NamedPipeServerStream controller)
    {
        using var user = WindowsIdentity.GetCurrent();
        if (!user.IsSystem || !SupportService.UsingNativeBroker || !controller.IsConnected)
            throw new InputBlockedException("Ctrl+Alt+Del requires the installed support service.");
        using var policy = Registry.LocalMachine.CreateSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System", true);
        const string name = "SoftwareSASGeneration";
        System.Runtime.ExceptionServices.ExceptionDispatchInfo? failure = null;
        int Execute(Step step)
        {
            try
            {
                switch (step)
                {
                    case Step.Read: return policy.GetValue(name) switch { null => -1, 1 => 1, 3 => 3, _ => 0 };
                    case Step.Begin:
                        if (policy.GetValue(name) != null) return 0;
                        policy.SetValue(name, 1, RegistryValueKind.DWord);
                        break;
                    case Step.Send: controller.RunAsClient(() => SendSAS(false)); break;
                    case Step.Restore:
                        if (policy.GetValue(name) is 1) policy.DeleteValue(name, false);
                        break;
                    default: return 0;
                }
                return 1;
            }
            catch (Exception ex)
            {
                failure ??= System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(ex);
                return 0;
            }
        }
        int result = Dispatch(user.IsSystem ? 1 : 0, Execute);
        failure?.Throw();
        if (result != 1) throw new InputBlockedException("Windows policy blocks remote Ctrl+Alt+Del. Allow Services in 'Disable or enable software Secure Attention Sequence' on the remote Windows device.");
    }
#else
    private static readonly object Sync = new();
    internal static bool PolicyAllowsService(object? value) => value is null or 1 or 3;

    internal static void Send(NamedPipeServerStream controller)
    {
        if (!WindowsIdentity.GetCurrent().IsSystem) throw new InputBlockedException("Ctrl+Alt+Del requires the installed support service.");
        lock (Sync)
        {
            using var policy = Registry.LocalMachine.CreateSubKey(@"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System", true);
            const string name = "SoftwareSASGeneration";
            object? saved = policy.GetValue(name);
            if (!PolicyAllowsService(saved)) throw new InputBlockedException("Windows policy blocks remote Ctrl+Alt+Del. Allow Services in 'Disable or enable software Secure Attention Sequence' on the remote Windows device.");
            // Enable only for this explicit request when no policy was configured.
            // Never override an administrator's existing policy.
            if (saved == null) policy.SetValue(name, 1, RegistryValueKind.DWord);
            try { controller.RunAsClient(() => SendSAS(false)); }
            finally { if (saved == null && policy.GetValue(name) is 1) policy.DeleteValue(name, false); }
        }
    }

#endif
    [DllImport("sas.dll")] private static extern void SendSAS([MarshalAs(UnmanagedType.Bool)] bool asUser);
}
