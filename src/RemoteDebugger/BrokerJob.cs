namespace RemoteDebugger;

internal enum BrokerJob
{
    UnattendedConfigure,
    UnattendedClaim,
    UnattendedDesktopStatus,
    UnattendedReleaseDesktop,
    UnattendedAttach,
    UnattendedShutdown,
    ConsoleShare,
    ConsoleForget,
    MaintenanceVerifyRD,
    MaintenanceRepairRD,
    UnattendedSecureAttention,
    PlatformStatus,
    UpdaterPrepare,
    UpdaterEnrolled,
    UpdaterCheckNow,
    FirewallEnsure,
    UpdateStage,
    UpdateArm,
    UpdateStartupHealthy,
    UpdateProbe,
    UpdateRemoteHealthy,
    UpdateStatus,
    UpdateCancel,
    PowerAbandonRestart,
    PowerPreflight,
    PowerValidateLogin,
    PowerIssue,
    PowerCancel,
    PowerReturned,
    FirewallWanOpen,
    MaintenanceOpen,
}

internal static class BrokerJobs
{
    // Match the exact name before dispatch. A host and DLL with a different
    // slot order must fail closed instead of invoking a different operation.
    private static readonly (string Name, BrokerJob Job)[] Routes =
    [
        ("unattended.configure", BrokerJob.UnattendedConfigure),
        ("unattended.claim", BrokerJob.UnattendedClaim),
        ("unattended.desktopStatus", BrokerJob.UnattendedDesktopStatus),
        ("unattended.releaseDesktop", BrokerJob.UnattendedReleaseDesktop),
        ("unattended.attach", BrokerJob.UnattendedAttach),
        ("unattended.shutdown", BrokerJob.UnattendedShutdown),
        ("console.share", BrokerJob.ConsoleShare),
        ("console.forget", BrokerJob.ConsoleForget),
        ("maintenance.verifyRD", BrokerJob.MaintenanceVerifyRD),
        ("maintenance.repairRD", BrokerJob.MaintenanceRepairRD),
        ("unattended.secureAttention", BrokerJob.UnattendedSecureAttention),
        ("platform.status", BrokerJob.PlatformStatus),
        ("updater.prepare", BrokerJob.UpdaterPrepare),
        ("updater.enrolled", BrokerJob.UpdaterEnrolled),
        ("updater.checkNow", BrokerJob.UpdaterCheckNow),
        ("firewall.ensure", BrokerJob.FirewallEnsure),
        ("update.stage", BrokerJob.UpdateStage),
        ("update.arm", BrokerJob.UpdateArm),
        ("update.startupHealthy", BrokerJob.UpdateStartupHealthy),
        ("update.probe", BrokerJob.UpdateProbe),
        ("update.remoteHealthy", BrokerJob.UpdateRemoteHealthy),
        ("update.status", BrokerJob.UpdateStatus),
        ("update.cancel", BrokerJob.UpdateCancel),
        ("power.abandonRestart", BrokerJob.PowerAbandonRestart),
        ("power.preflight", BrokerJob.PowerPreflight),
        ("power.validateLogin", BrokerJob.PowerValidateLogin),
        ("power.issue", BrokerJob.PowerIssue),
        ("power.cancel", BrokerJob.PowerCancel),
        ("power.returned", BrokerJob.PowerReturned),
        ("firewall.wan.open", BrokerJob.FirewallWanOpen),
        ("maintenance.open", BrokerJob.MaintenanceOpen),
    ];

    internal static BrokerJob Bind(int slot, string operation) =>
        (uint)slot < Routes.Length && Routes[slot].Name == operation
            ? Routes[slot].Job : throw new ArgumentException("Unsupported privileged broker operation.");

#if !RD_NATIVE_DESKTOP
    internal static BrokerJob Resolve(string operation) => Bind(Array.FindIndex(Routes, r => r.Name == operation), operation);
#endif
}
