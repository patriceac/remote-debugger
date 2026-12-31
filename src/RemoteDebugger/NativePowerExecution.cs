#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Security.Principal;

namespace RemoteDebugger;

// Only the installed broker loads these functions. Client passwords never
// cross the callback ABI. The host retains WindowsIdentity impersonation.
internal static class NativePowerExecution
{
    internal enum Step { Save = 1, PrepareLogin, Countdown, Console, Commit, Rollback }
    private delegate int ConsoleCall(int session);
    private delegate int Apply(Step step, nint console);
    private delegate int IssueCall(int restart, int once, Apply apply);
    private delegate int CancelCall(int session, nint stopToken, out int aborted);
    private delegate int ModeCall(out int mode);
    private delegate int RecoverCall();
    private delegate int BootReady();
    private delegate int PreflightCall(int facts, BootReady probe);
    private static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(NativeSupportBroker.Module, name));
    private static readonly IssueCall Begin = Export<IssueCall>("rd_power_issue");
    private static readonly CancelCall Abort = Export<CancelCall>("rd_power_abort");
    private static readonly ModeCall Mode = Export<ModeCall>("rd_power_start_mode");
    private static readonly RecoverCall Recovery = Export<RecoverCall>("rd_power_recovery_start");
    private static readonly PreflightCall Inspect = Export<PreflightCall>("rd_power_preflight");

    internal static (string Constraint, bool ExistingReturn) Preflight(bool local, bool pending, bool automatic,
        bool secret, bool interactive, bool matching, Func<bool> bootReady)
    {
        int facts = (local ? 1 : 0) | (pending ? 2 : 0) | (automatic ? 4 : 0) |
            (secret ? 8 : 0) | (interactive ? 16 : 0) | (matching ? 32 : 0);
        int result = Inspect(facts, () =>
        {
            try { return bootReady() ? 1 : 0; }
            catch (Exception) { return 0; }
        });
        string constraint = (result & 255) switch
        {
            0 => "",
            1 => "local_account_required",
            2 => "existing_logon_configuration",
            3 => "interactive_sign_in_policy",
            4 => "preboot_input_or_unknown",
            _ => throw new InvalidDataException("Invalid power preflight response.")
        };
        return (constraint, (result & 256) != 0);
    }

    private static void Check(int error)
    {
        if (error != 0) throw new Win32Exception(error);
    }

    internal static int StartMode()
    {
        Check(Mode(out int mode));
        return mode;
    }

    internal static void EnsureRecoveryStart() => Check(Recovery());

    internal static void Issue(VerifiedProcessIdentity caller, string action, bool once, Action<Step> perform)
    {
        ExceptionDispatchInfo? failure = null;
        int Execute(Step step, nint console)
        {
            try
            {
                if (step == Step.Console)
                {
                    var submit = Marshal.GetDelegateForFunctionPointer<ConsoleCall>(console);
                    Check(InteractiveProcessLauncher.AsConsoleUser(caller, () => submit(caller.SessionId)));
                }
                else perform(step);
                return 1;
            }
            catch (Exception ex)
            {
                failure ??= ExceptionDispatchInfo.Capture(ex);
                return 0;
            }
        }

        int restart = action switch { "restart" => 1, "shutdown" => 0, _ => throw new ArgumentException("Invalid power request.") };
        if (Begin(restart, once ? 1 : 0, Execute) != 1)
        {
            failure?.Throw();
            throw new InvalidOperationException("Windows did not accept the power request.");
        }
    }

    internal static bool Cancel(VerifiedProcessIdentity caller) =>
        InteractiveProcessLauncher.AsConsoleUser(caller, () =>
        {
            Check(Abort(caller.SessionId, 0, out int aborted));
            return aborted == 1;
        });

    // SCM stop has no console caller and may only abort a pending countdown.
    internal static bool AbortOnStop()
    {
        using var identity = WindowsIdentity.GetCurrent(TokenAccessLevels.AdjustPrivileges | TokenAccessLevels.Query);
        if (!identity.IsSystem) throw new UnauthorizedAccessException();
        var token = identity.AccessToken;
        Check(Abort(0, token.DangerousGetHandle(), out int aborted));
        GC.KeepAlive(token);
        return aborted == 1;
    }
}
#endif
