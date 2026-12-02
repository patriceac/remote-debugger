using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger.Platform.Tests;

public sealed class FleetComputerStoreTests
{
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
