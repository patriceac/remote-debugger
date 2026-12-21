using RemoteDebugger.Core;
using Xunit;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger.Platform.Tests;

public sealed class ControllerRosterTests
{
    [Fact]
    public void SnapshotSharesOnlyNamedRemoteIdentities()
    {
        string self = new('A', 64), phone = new('b', 64), pc = new('C', 64);
        var local = new Peer("PC", "192.0.2.1", 45832, self.ToLowerInvariant());
        Assert.True(PeerDiscovery.IsLocalPeer(local, null, self));
        var known = ControllerRoster.Snapshot([
            new(local),
            new(new Peer("  Yolande (Android)  ", "192.0.2.2", 45832, phone, "RD-1111-2222-3333-4444", "android")),
            new(new Peer("RD-Office", "192.0.2.3", 45832, pc)),
            new(new Peer("192.0.2.4", "192.0.2.4", 45832, new string('D', 64))),
            new(new Peer("RD-0000-0000-0000-0000", "192.0.2.5", 45832, new string('E', 64))),
            new(new Peer("Invalid", "192.0.2.6", 45832, "")),
            new(new Peer("Removed", "192.0.2.7", 45832, new string('F', 64))) { Removed = true }
        ], self);
        Assert.Equal(Json.Text(new[] {
            new { fingerprint = phone.ToUpperInvariant(), name = "Yolande", platform = "android" },
            new { fingerprint = pc, name = "RD-Office", platform = "windows" }
        }), Json.Text(known));
    }

    [Fact]
    public void MergeKeepsLocalRoutesAndLiveStateButCannotInventAConnection()
    {
        string local = new('A', 64), forgotten = new('B', 64), live = new('C', 64), saved = new('D', 64), remote = new('E', 64);
        var old = new FleetDevice(new Peer("Old", "192.0.2.5", 45832, saved, Platform: "android"),
            Version: "0.9.0", State: "offline") { LastRoute = "Direct", LastSeenUtc = DateTimeOffset.UtcNow };
        var online = new FleetDevice(new Peer("Live", "192.0.2.8", 45832, live), Online: true);
        var fleet = new Dictionary<string, FleetDevice>(StringComparer.OrdinalIgnoreCase) { [saved] = old, [live] = online };
        ControllerRoster.Row[] rows = [
            new(local, "This PC", "windows"), new(forgotten, "Forgotten", "android"), new(live, "Stale", "windows"),
            new(saved, "New", "android"), new(remote, "Other PC", "windows")
        ];
        Assert.True(ControllerRoster.Merge(fleet, rows, local, id => id == forgotten));
        Assert.Equal(3, fleet.Count);
        Assert.Equal(online, fleet[live]);
        Assert.Equal(old with { Peer = old.Peer with { Name = "New" } }, fleet[saved]);
        var history = fleet[remote];
        Assert.False(history.Online);
        Assert.False(history.Peer.HasEndpoint);
        Assert.Null(history.KnownDirectAddress);
        Assert.False(history.NeedsDirectUpdate("hash", new DirectEndpoint("wan.example", 45832)));
        Assert.Throws<InvalidOperationException>(() => InternetSettings.Target(history.Peer, ""));
        Assert.False(ControllerRoster.Merge(fleet, rows, local, id => id == forgotten));
    }
}
