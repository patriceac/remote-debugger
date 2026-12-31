using System.IO;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger.Lab;

internal sealed partial class PowerCredentialFixture
{
    internal Binding Identity { get; }
    private readonly string protectedPassword;

    private PowerCredentialFixture(Binding identity, string protectedPassword)
    { Identity = identity; this.protectedPassword = protectedPassword; }

    internal static PowerCredentialFixture Read(string? path)
    {
        using var document = ReadEnvelope(path);
        var value = document.RootElement;
        using var identity = WindowsIdentity.GetCurrent();
        var binding = ReadBinding(value, identity.User?.Value);
        return new(binding, value.GetProperty("ProtectedPassword").GetString()!);
    }

    internal void EnterPassword(JsonElement peer)
        => EnterPasswordAsync(peer, password => { Native.TypeText(0, password); return Task.CompletedTask; }).GetAwaiter().GetResult();

    internal async Task EnterPasswordAsync(JsonElement peer, Func<string, Task> enter)
    {
        RequirePeerBinding(Identity, peer.Deserialize<Binding>(Json.Options) ?? throw new IOException("The target credential binding is missing."));
        byte[] encrypted = Convert.FromBase64String(protectedPassword);
        byte[]? clear = null;
        try
        {
            clear = ProtectedData.Unprotect(encrypted, null, DataProtectionScope.CurrentUser);
            if (clear.Length is < 1 or > 8192) throw new IOException("The guest password fixture has an invalid size.");
            await enter(Encoding.UTF8.GetString(clear));
        }
        finally
        {
            if (clear != null) CryptographicOperations.ZeroMemory(clear);
            CryptographicOperations.ZeroMemory(encrypted);
        }
    }
}
