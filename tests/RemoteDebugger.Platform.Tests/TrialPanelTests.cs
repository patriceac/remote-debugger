using RemoteDebugger;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class TrialPanelTests
{
    private static readonly string Target = new('A', 64);
    private static readonly string Self = new('B', 64);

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
    public void TrialAcceptsOnlyTheTwoExactUiRequests()
    {
        string[] maintenance = ["--trial-maintenance-dialog", Target];
        string[] settings = ["--trial-support-settings"];
        Assert.False(TrialPanel.Requested(["--startup"]));
        Assert.Null(TrialPanel.Parse(maintenance, false));
        Assert.Null(TrialPanel.Parse(settings, false));
        Assert.Equal(Target, TrialPanel.Parse(maintenance, true)!.Fingerprint);
        Assert.Null(TrialPanel.Parse(settings, true)!.Fingerprint);
        foreach (string[] invalid in new string[][] {
            [..maintenance, "repair"], [..settings, "--enable-support"], ["--data-root", "other", ..settings],
            [maintenance[0], Target.ToLowerInvariant()], [maintenance[0], "name"], [maintenance[0]], [settings[0] + "=on"]
        })
        {
            Assert.True(TrialPanel.Requested(invalid));
            Assert.Null(TrialPanel.Parse(invalid, true));
        }
    }

    [Fact]
    public void RequiresFreshMatchingWindowsMembershipAndRejectsSelf()
    {
        var panel = new TrialPanel(Target);
        var row = new ControllerRoster.Row(Target, "PC", "windows");
        Dictionary<string, ControllerRoster.Row> roster = new() { [Target] = row };
        Assert.True(panel.Approved(roster, Self));
        Assert.False(panel.Approved(roster, Target));
        Assert.False(panel.Approved(null, Self));
        Assert.False(panel.Approved([], Self));
        roster[Target] = row with { Platform = "android" };
        Assert.False(panel.Approved(roster, Self));
        roster[Target] = row with { Fingerprint = Self };
        Assert.False(panel.Approved(roster, Self));
    }
}
