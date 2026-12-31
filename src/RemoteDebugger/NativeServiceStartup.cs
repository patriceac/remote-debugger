#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed partial class SupportBrokerHost
{
    private enum Fact { Update = 1, Restart, Trial = 4, Feed, Standby = 7, Ready, Enrolled }
    private enum Step { QueryAccess = 1, ApplicationAccess, AfterCommit, Migrate, Enroll }
    private delegate int Probe(Fact fact);
    private delegate int Effect(Step step);
    private delegate nint CheckNow(Probe read);
    private delegate int Background(SafeWaitHandle stop, byte[] security, byte[] authority, int length,
        [MarshalAs(UnmanagedType.LPStr)] string publisher, Probe read, Effect execute);
    private static readonly Background RunBackground = NativeSupportBroker.Export<Background>("rd_service_background");
    private static readonly CheckNow RequestCheck = NativeSupportBroker.Export<CheckNow>("rd_update_check_now");

    private object CheckForUpdatesNow()
    {
        nint error = RequestCheck(ReadStartupFact);
        if (error != 0) throw new InvalidOperationException(Marshal.PtrToStringUTF8(error));
        return new { requested = true };
    }

    // The Rust service borrows these handles and delegates until both listeners
    // have stopped. The managed callbacks perform only installed-host effects.
    private Task StartBackground() => Task.Factory.StartNew(() =>
    {
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        var security = SupportPipeSecurity.Create(interactive.Value).GetSecurityDescriptorBinaryForm();
        var authority = Convert.FromBase64String(UpdateAdminProof.TrustedPublicKey);
        int error = RunBackground(lifetime.WaitHandle.SafeWaitHandle, security, authority, authority.Length,
            configuration.PublisherThumbprint, ReadStartupFact, StartupEffect);
        if (error != 0) throw new System.ComponentModel.Win32Exception(error);
    }, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);

    private int ReadStartupFact(Fact fact)
    {
        try
        {
            bool present = fact switch
            {
                Fact.Update => updates.HasActiveWork,
                Fact.Restart => power.RestartPending,
                Fact.Trial => UpdateTrial.IsPending,
                Fact.Feed => File.Exists(WindowsFeed.Pending),
                Fact.Standby => NativeStandby.Busy,
                Fact.Ready => UpdaterEnrollment.Ready,
                Fact.Enrolled => File.Exists(WindowsFeed.Enrolled),
                _ => throw new InvalidDataException("Unknown service startup probe.")
            };
            return present ? 1 : 0;
        }
        catch (Exception ex)
        {
            System.Diagnostics.Trace.WriteLine("Service startup probe failed: " + ex.GetType().Name);
            return -1;
        }
    }

    private int StartupEffect(Step step)
    {
        try
        {
            lifetime.ThrowIfCancellationRequested();
            switch (step)
            {
                case Step.QueryAccess: EnsureQueryAccess(); break;
                case Step.ApplicationAccess:
                    using (ConsoleShareBroker.OpenInteractiveApplication(configuration.PublisherThumbprint)) { }
                    break;
                case Step.AfterCommit: RuntimeCache.AfterCommit(); break;
                case Step.Migrate: MigrateUpdater(); break;
                case Step.Enroll:
                    UpdaterEnrollment.StartMachineAsync(configuration, MachineEnrollmentIdentity, lifetime).GetAwaiter().GetResult();
                    break;
                default: return -1;
            }
            return 0;
        }
        catch (Exception ex)
        {
            System.Diagnostics.Trace.WriteLine($"Support startup {step} deferred: {ex.GetType().Name}");
            return -1;
        }
    }
}
#endif
