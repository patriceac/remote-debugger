using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class AuditLifecycleTests
{
    [Theory]
    [InlineData(UpdateTransactionState.Staged, true)]
    [InlineData(UpdateTransactionState.Completed, true)]
    [InlineData(UpdateTransactionState.Armed, false)]
    [InlineData(UpdateTransactionState.Replacing, false)]
    [InlineData(UpdateTransactionState.AwaitingStartupHealth, false)]
    [InlineData(UpdateTransactionState.RunningPendingRemoteHealth, false)]
    public void UninstallRefusesActiveReplacementAndHealthChecks(UpdateTransactionState state, bool expected) =>
        Assert.Equal(expected, SupportInstaller.CanUninstall(state));

    [Fact]
    public void ConsoleShareRejectsInvalidAndOversizedInputRequests()
    {
        var request = new Request(Guid.NewGuid().ToString(), "", "ui.input", Json.Element(new { kind = "release" }));
        ConsoleShare.ValidateInputRequest(request);
        Assert.Throws<ArgumentException>(() => ConsoleShare.ValidateInputRequest(request with { Operation = "command" }));
        Assert.Throws<ArgumentException>(() => ConsoleShare.ValidateInputRequest(request with { Operation = "desktop.capture" }));
        Assert.Throws<ArgumentException>(() => ConsoleShare.ValidateInputRequest(request with { Id = "not-a-request" }));
        Assert.Throws<ArgumentException>(() => ConsoleShare.ValidateInputRequest(request with { Args = Json.Element(new { text = new string('x', 32769) }) }));
    }
}
