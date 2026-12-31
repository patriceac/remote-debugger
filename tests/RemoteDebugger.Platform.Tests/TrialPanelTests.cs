using RemoteDebugger;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class TrialPanelTests
{
    [Fact]
    public void OnlyDefaultWorkspaceStartsCanOpenTheNativeDesktop()
    {
        Assert.True(SupportInstaller.UpdateGuard.TrialWorkspace([]));
        Assert.True(SupportInstaller.UpdateGuard.TrialWorkspace(["--controller"]));
        Assert.False(SupportInstaller.UpdateGuard.TrialWorkspace(["--controller", "--data-root", "other"]));
        Assert.False(SupportInstaller.UpdateGuard.TrialWorkspace(["--startup"]));
    }

    [Fact]
    public void PairedCliOnlyDelegatesNonInteractiveQueries()
    {
        Assert.True(SupportInstaller.UpdateGuard.TrialQuery(["cli", "catalog-search", "--query", "Example app"]));
        Assert.True(SupportInstaller.UpdateGuard.TrialQuery(["cli", "auto-wan", "status"]));
        Assert.True(SupportInstaller.UpdateGuard.TrialQuery(["cli", "screenshot", "--monitor", "1", "--file", "test.jpg"]));
        foreach (var args in new string[][] {
            ["cli", "auto-wan", "on"], ["cli", "device-id", "--new"], ["cli", "connected", "--worker"],
            ["cli", "screenshot", "--file", "test.jpg", "--connection", "other"],
            ["cli", "call", "--request", "-"], ["cli", "pair"], ["cli", "platform-provision"], ["--startup"]
        }) Assert.False(SupportInstaller.UpdateGuard.TrialQuery(args));
    }

    [Fact]
    public void RetiredPanelSwitchesCannotFallThroughToStartup()
    {
        Assert.False(Program.RetiredPanelRequest(["--startup"]));
        Assert.True(Program.RetiredPanelRequest(["--trial-maintenance-dialog", new string('A', 64)]));
        Assert.True(Program.RetiredPanelRequest(["--trial-support-settings"]));
        Assert.True(Program.RetiredPanelRequest(["--enable-support", "--TRIAL-SUPPORT-SETTINGS=on"]));
    }
}
