using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger.Platform.Tests;

public sealed class FleetComputerStoreTests
{
    [Fact]
    public void LastSelectedIdentitySurvivesAStoreReloadWithoutSavingTheAddress()
    {
        string root = Directory.CreateTempSubdirectory("RD-selection-").FullName;
        try
        {
            var store = new FleetComputerStore(root);
            var peer = new Peer("PC", "192.0.2.12", 45832, Safety.Hash("chosen"));
            store.RememberSelection(peer with { Fingerprint = Safety.Hash("other") });
            store.RememberSelection(peer);
            var reopened = new FleetComputerStore(root);
            reopened.Load();
            Assert.Equal(peer.Fingerprint, reopened.SelectedFingerprint);
            Assert.Equal(Convert.FromHexString(peer.Fingerprint), Vault.Read(Path.Combine(root, "selected-device.dpapi")));
        }
        finally { Directory.Delete(root, true); }
    }

    [Fact]
    public void DiscoveryAndRouteChangesPreserveTheSuccessfulConnectionTimeAcrossReload()
    {
        var peer = new Peer("PC", "192.0.2.12", 45832, new string('A', 64));
        var legacy = JsonSerializer.Deserialize<FleetDevice>(Json.Text(new { peer }), Json.Options)!;
        Assert.Null(legacy.LastSeenUtc);
        var found = legacy.Observe(peer);
        Assert.NotNull(found.LastSeenUtc);
        Assert.Null(found.LastConnectionUtc);
        Assert.Empty(found.LastRoute);

        var start = DateTimeOffset.UtcNow;
        var session = found.Connected(start, "Relay", first: true)
            .Connected(start.AddSeconds(5), "Direct LAN", first: false);
        Assert.True(session.Online);
        var saved = JsonSerializer.Deserialize<FleetDevice>(Json.Text(session), Json.Options)!;
        Assert.Equal(start.AddSeconds(5), saved.LastSeenUtc);
        Assert.Equal(start, saved.LastConnectionUtc);
        Assert.Equal("Direct LAN", saved.Observe(peer with { Host = "192.0.2.20" }).LastRoute);
    }

    [Fact]
    public void RemovalSurvivesReloadAndMatchesTheIdentityAtItsNewAddress()
    {
        string root = Path.Combine(Path.GetTempPath(), "RemoteDebugger-Fleet-" + Guid.NewGuid().ToString("N"));
        try
        {
            var target = new Peer("Fixture PC", "192.0.2.12", 45832, new string('A', 64));
            var other = target with { Host = "192.0.2.15", Fingerprint = new string('B', 64) };
            FleetDevice[] original = [new(target), new(other)];
            Vault.Save(Path.Combine(root, "devices.dpapi"), JsonSerializer.SerializeToUtf8Bytes(original, Json.Options));
            var first = new FleetComputerStore(root);
            first.Remove(target, first.Load());

            var reopened = new FleetComputerStore(root);
            var saved = reopened.Load();
            Assert.Equal(other, Assert.Single(saved).Peer);
            var rediscovered = target with { Name = "Renamed PC", Host = "192.0.2.20", Fingerprint = new string('a', 64) };
            Assert.True(reopened.IsRemoved(FleetComputerStore.Key(rediscovered)));
            Assert.False(reopened.IsRemoved(FleetComputerStore.Key(other)));

            reopened.Save(saved);
            var afterRefresh = new FleetComputerStore(root);
            Assert.Equal(other, Assert.Single(afterRefresh.Load()).Peer);
            Assert.True(afterRefresh.IsRemoved(FleetComputerStore.Key(rediscovered)));
            afterRefresh.AllowAgain(FleetComputerStore.Key(rediscovered), saved);
            var afterPairing = new FleetComputerStore(root);
            Assert.Equal(other, Assert.Single(afterPairing.Load()).Peer);
            Assert.False(afterPairing.IsRemoved(FleetComputerStore.Key(rediscovered)));
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
}
