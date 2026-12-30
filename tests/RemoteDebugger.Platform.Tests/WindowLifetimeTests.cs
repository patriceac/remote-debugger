using RemoteDebugger;
using System.Windows.Forms;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class WindowLifetimeTests
{
    [Fact]
    public void ConsolePollsDeferExitAndRealWorkRestartsTheIdlePeriod()
    {
        long since = 0;
        Assert.False(MainForm.CanReleaseWorkspace(ref since, 1, false, false));
        Assert.False(MainForm.CanReleaseWorkspace(ref since, 3_001, false, true));
        Assert.False(MainForm.CanReleaseWorkspace(ref since, 10_001, false, true));
        Assert.True(MainForm.CanReleaseWorkspace(ref since, 10_002, false, false));
        Assert.False(MainForm.CanReleaseWorkspace(ref since, 10_003, true, false));
        Assert.False(MainForm.CanReleaseWorkspace(ref since, 20_004, false, false));
        Assert.True(MainForm.CanReleaseWorkspace(ref since, 30_004, false, false));
    }

    [Fact]
    public void PrivateTrialCannotServeAsAnUpdateSource()
    {
        if (NativeStandby.Trial)
            Assert.Throws<InvalidOperationException>(NativeStandby.RequireDistributableBuild);
        else NativeStandby.RequireDistributableBuild();
    }

    [Fact]
    public void LocalTrialRequiresTheApprovedIdlePcAndRelease()
    {
        var current = new Version(0, 12, 6, 0);
        bool receiver = typeof(SupportInstaller).Assembly.EntryPoint?.DeclaringType?.Name == "TrialBootstrap";
        string allowed = receiver ? "pc-yolande2" : "pc-patrice";
        Assert.True(SupportInstaller.UpdateGuard.TrialHost(allowed, current, false, false));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost(receiver ? "PC-PATRICE" : "PC-YOLANDE2", current, false, false));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost("PC-YOLANDE", current, false, false));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost("another-pc", current, false, false));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost(allowed, current, true, false));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost(allowed, current, false, true));
        Assert.False(SupportInstaller.UpdateGuard.TrialHost(allowed, new Version(0, 12, 7, 0), false, false));
    }

    [Fact]
    public void OnlyAutomaticLaunchesStartInTheTray()
    {
        Assert.False(WindowLifetime.StartInTray([]));
        Assert.True(WindowLifetime.StartInTray(["--startup"]));
        Assert.True(WindowLifetime.StartInTray(["--machine-startup"]));
        Assert.True(WindowLifetime.StartInTray(["--resume-update"]));
        Assert.False(WindowLifetime.StartInTray(["--controller"]));
        Assert.False(WindowLifetime.StartInTray(["--security"]));
        Assert.False(WindowLifetime.StartInTray(["--admin-setup"]));
    }

    [Theory]
    [InlineData(AgentStopReason.SupportEnded, false)]
    [InlineData(AgentStopReason.UpdateReplacement, true)]
    public void PlannedUpdateStillExitsSoReplacementCanStart(AgentStopReason reason, bool exit) =>
        Assert.Equal(exit, WindowLifetime.ExitAfterAgentStop(reason));

    [Theory]
    [InlineData(AgentStopReason.SupportEnded, true)]
    [InlineData(AgentStopReason.UpdateReplacement, false)]
    public void OrdinarySupportEndRestartsAvailabilityWithoutClosingTheWorkspace(AgentStopReason reason, bool restart) =>
        Assert.Equal(restart, WindowLifetime.RestartAfterAgentStop(reason));

    [Theory]
    [InlineData(false, false, false, true)]
    [InlineData(true, true, false, true)]
    [InlineData(true, false, true, true)]
    [InlineData(true, false, false, false)]
    public void StartupEnablesSupportOnlyWhenTheProfileIsReadyOrExplicitlyRequested(
        bool privateInternet, bool protectedProfileAvailable, bool explicitRequest, bool enabled) =>
        Assert.Equal(enabled, WindowLifetime.EnableSupportAtStartup(privateInternet, protectedProfileAvailable, explicitRequest));

    [Theory]
    [InlineData(CloseReason.UserClosing, false, true)]
    [InlineData(CloseReason.UserClosing, true, false)]
    [InlineData(CloseReason.WindowsShutDown, false, false)]
    [InlineData(CloseReason.ApplicationExitCall, false, false)]
    [InlineData(CloseReason.TaskManagerClosing, false, true)]
    [InlineData(CloseReason.None, false, true)]
    public void OnlyOrdinaryWindowCloseKeepsApplicationRunning(CloseReason reason, bool quitting, bool hide) =>
        Assert.Equal(hide, WindowLifetime.HideToTray(reason, quitting));

    [Fact]
    public void DiscoveryRefreshesOncePerVisibleOpenOrRestore()
    {
        var gate = new DiscoveryRefreshGate();
        Assert.False(gate.ShouldRefresh(false, true, 0)); // Background startup remains in the tray.
        Assert.True(gate.ShouldRefresh(true, true, 0));
        gate.RefreshStarted(0);
        Assert.False(gate.ShouldRefresh(true, true, 1)); // Activation and resize do not refresh again.
        Assert.False(gate.ShouldRefresh(false, true, 2));
        Assert.True(gate.ShouldRefresh(true, true, 3)); // Tray or taskbar restore starts a new open.
    }

    [Fact]
    public void RestoreDuringCancelledDiscoveryRefreshesOnceThePreviousScanStops()
    {
        var gate = new DiscoveryRefreshGate();
        gate.RefreshStarted(0);
        Assert.False(gate.ShouldRefresh(false, false, 1));
        Assert.False(gate.ShouldRefresh(true, false, 2));
        Assert.True(gate.ShouldRefresh(true, true, 3));
        gate.RefreshStarted(3);
        Assert.False(gate.ShouldRefresh(true, true, 4));
    }

    [Fact]
    public void OpeningOnAgentPageWaitsForTheControllerPage()
    {
        var gate = new DiscoveryRefreshGate();
        Assert.False(gate.ShouldRefresh(false, true, 0));
        Assert.True(gate.ShouldRefresh(true, true, 1));
        gate.RefreshStarted(1);
        Assert.False(gate.ShouldRefresh(true, true, 2));
    }

    [Fact]
    public void LostWindowsPeerGetsOneEarlyRefreshWhenTheControllerIsReady()
    {
        var gate = new DiscoveryRefreshGate();
        gate.RefreshStarted(0);
        gate.WindowsPeerLost(1_000);
        Assert.False(gate.ShouldRefresh(true, true, 20_999));
        Assert.False(gate.ShouldRefresh(true, false, 21_000));
        Assert.True(gate.ShouldRefresh(true, true, 21_000));
        gate.RefreshStarted(21_000);
        Assert.False(gate.ShouldRefresh(true, true, 41_000));
        Assert.True(gate.ShouldRefresh(true, true, 321_000));
    }

    [Fact]
    public void DiscoveryRefreshIsDueFiveMinutesAfterTheLastScanAndWaitsForAnIdleController()
    {
        const long fiveMinutes = 300_000;
        var gate = new DiscoveryRefreshGate();
        gate.RefreshStarted(0);
        Assert.False(gate.ShouldRefresh(true, true, fiveMinutes - 1));
        Assert.False(gate.ShouldRefresh(true, false, fiveMinutes));
        Assert.True(gate.ShouldRefresh(true, true, fiveMinutes));

        gate.RefreshStarted(fiveMinutes + 1); // A manual refresh resets the same schedule.
        Assert.False(gate.ShouldRefresh(true, true, 2 * fiveMinutes));
        Assert.True(gate.ShouldRefresh(true, true, 2 * fiveMinutes + 1));
    }
}
