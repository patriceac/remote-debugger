using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class WindowsAdminTests
{
    [Fact]
    public async Task SlowAccountLookupCannotBlockHeartbeatOrAdvertisePrivileges()
    {
        var pending = new TaskCompletionSource<object>();
        var status = Assert.IsType<MaintenanceSessionStatus>(
            await AgentServer.BoundedMaintenanceAsync(pending.Task, CancellationToken.None));
        Assert.False(status.Active || status.BrokerAvailable || status.InputReady);
        Assert.False(pending.Task.IsCompleted);
    }

    [Fact]
    public void SignInNeverInheritsThePreviousDesktopsPrivileges()
    {
        Assert.True(AgentServer.IsSignInOperation("screen.stream", false));
        Assert.True(AgentServer.IsSignInOperation("maintenance.status", false));
        Assert.True(AgentServer.IsSignInOperation("update.snapshot", false));
        foreach (var op in new[] { "maintenance.repairRD", "maintenance.session", "maintenance.elevated", "command", "start", "file.upload" })
        {
            Assert.False(AgentServer.IsSignInOperation(op, false));
            Assert.False(AgentServer.IsSignInOperation(op, true));
        }
    }

    [Fact]
    public void OnlyAnAdministratorOrItsUacFilteredTokenIsEligible()
    {
        Assert.True(WindowsAdmin.HasAdminRole(1, true, false));
        Assert.True(WindowsAdmin.HasAdminRole(2, true, false));
        Assert.True(WindowsAdmin.HasAdminRole(3, false, true));
        Assert.False(WindowsAdmin.HasAdminRole(1, false, false));
        Assert.False(WindowsAdmin.HasAdminRole(1, false, true));
        Assert.False(WindowsAdmin.HasAdminRole(3, false, false));
        Assert.False(WindowsAdmin.HasAdminRole(-1, true, false));
        Assert.False(WindowsAdmin.IsActiveAdministrator(0, "S-1-5-18"));
    }
}
