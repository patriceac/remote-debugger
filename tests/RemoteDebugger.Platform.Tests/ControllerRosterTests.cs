using System.Net;
using System.Text;
using RemoteDebugger.Core;
using Xunit;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger.Platform.Tests;

public sealed class ControllerRosterTests
{
    [Fact]
    public void OnlyAnExplicitApprovalCanAddAnIdentity()
    {
        string self = new('A', 64), phone = new('b', 64);
        var local = new Peer("PC", "192.0.2.1", 45832, self.ToLowerInvariant());
        Assert.True(PeerDiscovery.IsLocalPeer(local, null, self));
        var device = new ControllerRoster.Row(phone, "  Yolande (Android)  ", "android");
        Assert.Equal(Json.Text(new { controllerFingerprint = self, approve = new {
            fingerprint = phone.ToUpperInvariant(), name = "Yolande", platform = "android" }}),
            Encoding.UTF8.GetString(ControllerRoster.RequestBody(self, approve: device)));
        Assert.Throws<ArgumentException>(() => ControllerRoster.RequestBody(self, phone, device));
        Assert.Equal(Json.Text(new { controllerFingerprint = self }), Encoding.UTF8.GetString(ControllerRoster.RequestBody(self)));
        Assert.Equal(Json.Text(new { controllerFingerprint = self, remove = phone.ToUpperInvariant() }),
            Encoding.UTF8.GetString(ControllerRoster.RequestBody(self, phone)));
    }

    [Fact]
    public async Task OutagePreservesTheGrantAndUnpairForgetsOnlyTheMatchingSavedSession()
    {
        string root = Directory.CreateTempSubdirectory("rd-unpair-").FullName;
        string path = Path.Combine(root, "controller.connection"), id = new('A', 64);
        try
        {
            new InternetSettings("https://relay.example", new string('A', 64), new string('B', 64), Guid.NewGuid().ToString("N")).Save(root);
            AgentServer.CreateIdentity(root);
            var self = AgentServer.StoredFingerprint(root)!;
            new RemoteClient(new Connection("pc", 443, id, new string('B', 64), "https://relay.example")).Save(path);
            var status = HttpStatusCode.ServiceUnavailable;
            ControllerAccess Client() => new((_, fp, _, _) => Task.FromResult(fp == self ? HttpStatusCode.NoContent : status));
            await Assert.ThrowsAsync<IOException>(() => Client().RequireAsync(root, id, default));
            status = HttpStatusCode.Gone;
            await Assert.ThrowsAsync<RemoteOperationException>(() => Client().RequireAsync(root, new string('C', 64), default));
            Assert.Equal(id, RemoteClient.Load(path).Connection.Fingerprint);
            var session = Client();
            await Assert.ThrowsAsync<RemoteOperationException>(() => session.RequireAsync(root, id, default));
            Assert.False(File.Exists(path));
            status = HttpStatusCode.NoContent;
            await Assert.ThrowsAsync<RemoteOperationException>(() => session.RequireAsync(root, id, default));
            var checks = new List<string>();
            var allowed = new ControllerAccess((_, fp, _, _) =>
            {
                checks.Add(fp);
                return Task.FromResult(HttpStatusCode.NoContent);
            });
            await allowed.RequireAsync(root, id, default);
            Assert.Equal(id, Assert.Single(checks));
            Assert.False(PrivateAccess.IsRemoved(root, InternetSettings.Load(root)!));

            var removed = new ControllerAccess((_, _, _, _) => Task.FromResult(HttpStatusCode.Gone));
            await Assert.ThrowsAsync<RemoteOperationException>(() => removed.RequireAsync(root, id, default));
            Assert.True(PrivateAccess.IsRemoved(root, InternetSettings.Load(root)!));
        }
        finally { Directory.Delete(root, true); }
    }

    [Fact]
    public void RelayOwnsMembershipAndLabelsWhileRoutesAndLiveStateStayLocal()
    {
        string local = new('A', 64), forgotten = new('B', 64), live = new('C', 64), saved = new('D', 64), remote = new('E', 64);
        var old = new FleetDevice(new Peer("Old", "192.0.2.5", 45832, saved, Platform: "android"),
            Version: "0.9.0", State: "offline") { LastRoute = "Direct", LastSeenUtc = DateTimeOffset.UtcNow };
        var online = new FleetDevice(new Peer("Live", "192.0.2.8", 45832, live), Online: true);
        var deleted = new Peer("Deleted", "192.0.2.7", 45832, forgotten);
        var fleet = new Dictionary<string, FleetDevice>(StringComparer.OrdinalIgnoreCase)
            { [saved] = old, [live] = online, [forgotten] = new(deleted) };
        var members = ControllerRoster.Parse(Reply(new(local, "This PC", "windows"), new(live, "Renamed", "windows"),
            new(saved, "New", "windows"), new(remote, "Other PC", "windows")), local, forgotten)!;
        var allowed = Assert.Single(ControllerRoster.Members([deleted, online.Peer], members, fleet));
        Assert.Equal("Renamed", allowed.Name);
        Assert.True(ControllerRoster.Reconcile(fleet, members));
        Assert.Equal(3, fleet.Count);
        Assert.Equal(online with { Peer = allowed }, fleet[live]);
        Assert.Equal(old with { Peer = old.Peer with { Name = "New", Platform = "windows" } }, fleet[saved]);
        var history = fleet[remote];
        Assert.False(history.Online);
        Assert.False(history.Peer.HasEndpoint);
        Assert.Null(history.KnownDirectAddress);
        Assert.False(history.NeedsDirectUpdate("hash", new DirectEndpoint("wan.example", 45832)));
        Assert.Throws<InvalidOperationException>(() => InternetSettings.Target(history.Peer, ""));
        Assert.False(ControllerRoster.Reconcile(fleet, members));
        Assert.Equal(allowed, Assert.Single(ControllerRoster.Members([deleted, online.Peer], null, fleet)));
    }

    [Fact]
    public void OnlyAnAcknowledgedEmptyRosterCanClearTheCache()
    {
        var peer = new Peer("PC", "192.0.2.8", 45832, new string('A', 64));
        var fleet = new Dictionary<string, FleetDevice> { [peer.Fingerprint] = new(peer) };
        var row = new ControllerRoster.Row(peer.Fingerprint, peer.Name, "windows");
        Assert.Null(ControllerRoster.Parse("{}"u8.ToArray(), null));
        Assert.Null(ControllerRoster.Parse(Reply(row, row with { Fingerprint = "" }), null));
        Assert.Null(ControllerRoster.Parse(Reply(row), null, peer.Fingerprint));
        var empty = ControllerRoster.Parse(Reply(), null, peer.Fingerprint)!;
        Assert.True(ControllerRoster.Reconcile(fleet, empty));
        Assert.Empty(ControllerRoster.Members([peer], null, fleet));
        Assert.Empty(fleet);
    }

    private static byte[] Reply(params ControllerRoster.Row[] devices) => Encoding.UTF8.GetBytes(Json.Text(new { devices }));
}
