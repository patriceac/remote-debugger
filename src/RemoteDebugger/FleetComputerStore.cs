using System.Text.Json;
using RemoteDebugger.Core;
using FleetDevice = RemoteDebugger.MainForm.FleetDevice;

namespace RemoteDebugger;

internal sealed class FleetComputerStore(string root)
{
    private readonly string path = Path.Combine(root, "devices.dpapi");
    private readonly Dictionary<string, FleetDevice> removed = new(StringComparer.OrdinalIgnoreCase);

    internal static string Key(Peer peer) => peer.Fingerprint.Length > 0 ? peer.Fingerprint : peer.Host;
    internal bool IsRemoved(string key) => removed.ContainsKey(key);
    internal bool ClearLocalRemovals()
    {
        if (removed.Count == 0) return false;
        removed.Clear();
        return true;
    }

    internal FleetDevice[] Load()
    {
        if (!File.Exists(path)) return [];
        var saved = JsonSerializer.Deserialize<FleetDevice[]>(Vault.Read(path), Json.Options) ?? [];
        foreach (var device in saved)
            if (device.Removed) removed[Key(device.Peer)] = device;
        return saved.Where(device => !IsRemoved(Key(device.Peer))).ToArray();
    }

    internal void Save(IEnumerable<FleetDevice> devices) => Write(devices.Concat(removed.Values));

    internal void Remove(Peer peer, IEnumerable<FleetDevice> devices)
    {
        string key = Key(peer);
        if (IsRemoved(key)) return;
        // Keep only the identity needed to suppress automatic discovery.
        var identity = new Peer("", peer.Fingerprint.Length == 0 ? peer.Host : "", 0, peer.Fingerprint);
        var marker = new FleetDevice(identity) { Removed = true };
        Write(devices.Where(device => !StringComparer.OrdinalIgnoreCase.Equals(Key(device.Peer), key))
            .Concat(removed.Values).Append(marker));
        removed.Add(key, marker);
    }

    internal void AllowAgain(string key, IEnumerable<FleetDevice> devices)
    {
        if (!IsRemoved(key)) return;
        Write(devices.Concat(removed.Values.Where(device => !StringComparer.OrdinalIgnoreCase.Equals(Key(device.Peer), key))));
        removed.Remove(key);
    }

    private void Write(IEnumerable<FleetDevice> devices) =>
        Vault.Save(path, JsonSerializer.SerializeToUtf8Bytes(devices, Json.Options));
}
