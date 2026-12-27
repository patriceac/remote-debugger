using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class MaintenanceFormTests
{
    [Fact]
    public void StatusIsBoundToTheSelectedPcAccountAndOperation()
    {
        var device = new MaintenanceDevice("pc", "target", "user", "Alice", true, null, null, null, null);
        var order = new MaintenanceOrder("job", "admin", "target", "install", MaintenanceOrder.Solitaire,
            "1.4.0", "hash", "user", 1, 2, "");
        var waiting = new MaintenanceJob(order, "pendingActivation", "", DateTimeOffset.UtcNow);
        var otherPc = waiting with { Order = order with { Target = "other" }, State = "installing" };
        var otherUser = waiting with { Order = order with { Account = "other" }, State = "queued" };
        var repair = waiting with { Order = order with { Operation = "repair", PackageId = MaintenanceOrder.Debugger }, State = "queued" };

        Assert.Same(waiting, MaintenanceForm.JobFor([otherPc, repair, waiting], device, "install",
            order.PackageId, order.Sha256, out bool blocked));
        Assert.False(blocked);
        Assert.Null(MaintenanceForm.JobFor([otherUser], device, "install", order.PackageId, order.Sha256, out blocked));
        Assert.True(blocked);
        Assert.Same(repair, MaintenanceForm.JobFor([otherUser, repair], device, "repair", MaintenanceOrder.Debugger, "", out blocked));
        Assert.False(blocked);
    }
}
