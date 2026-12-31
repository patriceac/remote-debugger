using RemoteDebugger;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class TrialPanelTests
{
    [Fact]
    public void StartupKeepsWorkerRoutesAndScopedClientOptionsSeparate()
    {
        Assert.Equal("Cli", NativeStartup.Parse(["cli", "connected", "--worker"]).Route);
        Assert.Equal("Startup", NativeStartup.Parse(["--startup"]).Route);
        var plan = NativeStartup.Parse(["--controller", "--data-root", "other", "--resume-update", "token"]);
        Assert.True(plan.ControllerOnly && plan.Silent && plan.EnableSupport);
        Assert.Equal("other", plan.DataRoot);
        Assert.Equal("token", plan.Ticket);
    }

    [Fact]
    public void RetiredPanelSwitchesCannotFallThroughToStartup()
    {
        Assert.False(Program.RetiredPanelRequest(["--startup"]));
        Assert.True(Program.RetiredPanelRequest(["--TRIAL-QUERY", "cli", "help"]));
        Assert.True(Program.RetiredPanelRequest(["--trial-maintenance-dialog", new string('A', 64)]));
        Assert.True(Program.RetiredPanelRequest(["--trial-support-settings"]));
        Assert.True(Program.RetiredPanelRequest(["--enable-support", "--TRIAL-SUPPORT-SETTINGS=on"]));
    }
}
