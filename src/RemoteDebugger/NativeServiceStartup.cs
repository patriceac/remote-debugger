#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed partial class SupportBrokerHost
{
    private enum Fact { Update = 1, Restart, PowerJournal, Trial, Feed, Delivery, Standby, Ready, Enrolled }
    private enum Step { Wait, QueryAccess, ApplicationAccess, AfterCommit, Migrate, Listen, Enroll, Check, Done }
    private delegate int Probe(Fact fact);
    private delegate int BusyCheck(Probe read);
    private delegate Step Advance(Step completed, Probe read);
    private delegate nint CheckNow(Probe read);
    private delegate int UpdateListener(byte[] security, SafeWaitHandle stop,
        [MarshalAs(UnmanagedType.LPWStr)] string application, int length, byte[] authority, int size, Probe read);
    private static readonly BusyCheck CheckBusy = Marshal.GetDelegateForFunctionPointer<BusyCheck>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_service_busy"));
    private static readonly Advance Next = Marshal.GetDelegateForFunctionPointer<Advance>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_service_startup"));
    private static readonly CheckNow RequestCheck = Marshal.GetDelegateForFunctionPointer<CheckNow>(
        NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_update_check_now"));

    private object CheckForUpdatesNow()
    {
        nint error = RequestCheck(ReadStartupFact);
        if (error != 0) throw new InvalidOperationException(Marshal.PtrToStringUTF8(error));
        return new { requested = true };
    }

    private Task ListenForUpdateChecksAsync(Probe read) => Task.Factory.StartNew(() =>
    {
        var interactive = new SecurityIdentifier(WellKnownSidType.InteractiveSid, null);
        var security = SupportPipeSecurity.Create(interactive.Value).GetSecurityDescriptorBinaryForm();
        var listen = Marshal.GetDelegateForFunctionPointer<UpdateListener>(
            NativeLibrary.GetExport(NativeSupportBroker.Module, "rd_update_check_serve"));
        var application = SupportPlatformPaths.ApplicationExecutable;
        var authority = Convert.FromBase64String(UpdateAdminProof.TrustedPublicKey);
        int error = listen(security, lifetime.WaitHandle.SafeWaitHandle, application, application.Length,
            authority, authority.Length, read);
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
                Fact.PowerJournal => File.Exists(Path.Combine(SupportPlatformPaths.StateDirectory, "power-operation.json")),
                Fact.Trial => UpdateTrial.IsPending,
                Fact.Feed => File.Exists(WindowsFeed.Pending),
                Fact.Delivery => SoftwareDelivery.Active,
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

    private async Task AfterServiceStartAsync()
    {
        Probe read = ReadStartupFact;
        var step = Step.Wait;
        while (!lifetime.IsCancellationRequested)
        {
            step = Next(step, read);
            switch (step)
            {
                case Step.Wait: await Task.Delay(1000, lifetime); break;
                case Step.QueryAccess: EnsureQueryAccess(); break;
                case Step.ApplicationAccess: EnsureApplicationAccess(); break;
                case Step.AfterCommit: RuntimeCache.AfterCommit(); break;
                case Step.Migrate: MigrateUpdater(); break;
                case Step.Listen: _ = Task.Run(() => SoftwareDelivery.ListenAsync(configuration, lifetime), lifetime); break;
                case Step.Enroll: await UpdaterEnrollment.StartMachineAsync(configuration, MachineEnrollmentIdentity, lifetime); break;
                case Step.Check: await ListenForUpdateChecksAsync(read); break;
                case Step.Done: return;
                default: throw new InvalidDataException("Unknown service startup action.");
            }
        }
    }
}
#endif
