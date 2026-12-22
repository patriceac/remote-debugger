using RemoteDebugger.Core;
using Xunit;

public sealed class SupportSessionTests
{
    private sealed class Clock : TimeProvider
    {
        private long ticks;
        public override long TimestampFrequency => TimeSpan.TicksPerSecond;
        public override long GetTimestamp() => ticks;
        public override DateTimeOffset GetUtcNow() => new DateTimeOffset(2026, 9, 11, 12, 0, 0, TimeSpan.Zero) + TimeSpan.FromTicks(ticks);
        public void Advance(TimeSpan duration) => ticks += duration.Ticks;
    }
    [Fact] public void UnpairedLaunchHasNoDisconnectDeadline()
    {
        var clock = new Clock(); var session = new SupportSession(clock); clock.Advance(TimeSpan.FromHours(3));
        Assert.False(session.Snapshot.Connected); Assert.Null(session.Snapshot.DisconnectDeadlineUtc); Assert.False(session.ShouldExit);
    }
    [Fact] public void MissingHeartbeatsExitAfterTenMinuteGrace()
    {
        var clock = new Clock(); var session = new SupportSession(clock); session.Pair(true);
        clock.Advance(SupportSession.HeartbeatTimeout); Assert.False(session.Snapshot.Connected); Assert.False(session.ShouldExit);
        clock.Advance(SupportSession.DisconnectGrace - TimeSpan.FromMilliseconds(1)); Assert.False(session.ShouldExit);
        clock.Advance(TimeSpan.FromMilliseconds(1)); Assert.True(session.ShouldExit);
    }
    [Fact] public void ReconnectionCancelsDeadline()
    {
        var clock = new Clock(); var session = new SupportSession(clock); session.Pair(true); session.Disconnect();
        clock.Advance(TimeSpan.FromMinutes(9)); session.Observe(); Assert.True(session.Snapshot.Connected); Assert.Null(session.Snapshot.DisconnectDeadlineUtc);
    }
    [Fact] public void ExpiredSessionCannotBeRevived()
    {
        var clock = new Clock(); var session = new SupportSession(clock); session.Pair(true); session.Disconnect();
        clock.Advance(TimeSpan.FromMinutes(10)); session.Observe(); Assert.True(session.ShouldExit); Assert.False(session.Snapshot.Connected);
    }
    [Fact] public void HealthyTrayHeartbeatKeepsLogicalSessionAlive()
    {
        var clock = new Clock(); var session = new SupportSession(clock); session.Pair(true);
        for (int i = 0; i < 800; i++) { clock.Advance(SupportSession.HeartbeatInterval); session.Observe(); }
        Assert.True(session.Snapshot.Connected); Assert.False(session.ShouldExit);
    }
    [Fact] public void DifferentBuildsCanStartAndResumeSupport()
    {
        var session = new SupportSession(); session.Pair(false);
        Assert.True(session.Snapshot.Ready); Assert.False(session.Snapshot.BinaryMatched);
        session.Disconnect(); Assert.False(session.Snapshot.Ready);
        session.Observe(); Assert.True(session.Snapshot.Ready); Assert.Equal("connected", session.Snapshot.State);
        session.End(); Assert.True(session.ShouldExit); Assert.False(session.Snapshot.Ready);
    }
    [Fact] public void AnUpdateIsNotLiveSupportEvenForMatchingBuilds()
    {
        bool updating = true;
        var session = new SupportSession(updating: () => updating); session.Pair(true);
        Assert.Equal("updating", session.Snapshot.State); Assert.False(session.Snapshot.Ready);
        updating = false; Assert.True(session.Snapshot.Ready);
    }
    [Fact] public void CompletedSecurityMigrationCanReleaseItsSessionWithoutStoppingSupport()
    {
        var clock = new Clock(); var session = new SupportSession(clock);
        session.Pair(true); session.Disconnect(); session.ResetForPairing();
        clock.Advance(TimeSpan.FromHours(1));
        Assert.False(session.ShouldExit); Assert.False(session.Snapshot.HasPaired);
        Assert.Null(session.Snapshot.DisconnectDeadlineUtc); Assert.Equal("pairing", session.Snapshot.State);
        session.Pair(true); Assert.True(session.Snapshot.Connected);
    }
    [Fact] public void PlannedRestartHasOneHourDeadlineAndOrdinaryDisconnectStillHasTenMinutes()
    {
        var clock = new Clock(); var session = new SupportSession(clock); session.Pair(true);
        session.AwaitRestart(clock.GetUtcNow().AddHours(1)); session.Disconnect();
        clock.Advance(TimeSpan.FromHours(1) - TimeSpan.FromTicks(1)); Assert.False(session.ShouldExit);
        clock.Advance(TimeSpan.FromTicks(1)); session.Observe();
        Assert.True(session.ShouldExit); Assert.False(session.Snapshot.Connected); Assert.Equal("ended", session.Snapshot.State);
        session.Pair(true); session.AwaitRestart(clock.GetUtcNow().AddHours(1)); session.CompleteRestart(); session.Disconnect();
        clock.Advance(TimeSpan.FromMinutes(10)); Assert.True(session.ShouldExit);
    }
}
