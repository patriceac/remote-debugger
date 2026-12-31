// Inspect only the guest fixture's envelope and account binding.
using System.Text.Json;

namespace RemoteDebugger.Lab;

internal sealed partial class PowerCredentialFixture
{
    internal sealed record Binding(string UserName, string UserSid, string PoolBaselineId);

    internal static JsonDocument ReadEnvelope(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) throw new IOException("The request-private guest credential fixture is missing.");
        var file = new FileInfo(path);
        if (!file.Exists || file.Length is < 1 or > 16384) throw new IOException("The guest credential fixture has an invalid size.");
        return JsonDocument.Parse(File.ReadAllText(path));
    }

    internal static Binding ReadBinding(JsonElement value, string? expectedSid)
    {
        if (value.GetProperty("FormatVersion").GetInt32() != 1 || value.GetProperty("Protection").GetString() != "DPAPI CurrentUser")
            throw new IOException("The guest credential fixture has an unsupported protection format.");
        var binding = new Binding(value.GetProperty("UserName").GetString()!, value.GetProperty("UserSid").GetString()!, value.GetProperty("PoolBaselineId").GetString()!);
        if (string.IsNullOrWhiteSpace(binding.UserName) || string.IsNullOrWhiteSpace(binding.UserSid) ||
            !Guid.TryParse(binding.PoolBaselineId, out _) ||
            binding.UserSid != expectedSid)
            throw new IOException("The guest credential fixture is not bound to this interactive baseline account.");
        return binding;
    }

    internal static void RequirePeerBinding(Binding local, Binding peer)
    {
        if (string.IsNullOrWhiteSpace(local.UserName) || string.IsNullOrWhiteSpace(local.UserSid) ||
            !Guid.TryParse(local.PoolBaselineId, out var localBaseline) || !Guid.TryParse(peer.PoolBaselineId, out var peerBaseline) ||
            localBaseline != peerBaseline || !string.Equals(local.UserName, peer.UserName, StringComparison.OrdinalIgnoreCase) ||
            !string.Equals(local.UserSid, peer.UserSid, StringComparison.Ordinal))
            throw new IOException("The target does not share the controller's managed baseline credential binding.");
    }
}
