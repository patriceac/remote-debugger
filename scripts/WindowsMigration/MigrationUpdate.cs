using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class MigrationUpdate(InternetSettings settings, MigrationRelay relay, ExecutableSnapshot payload,
    Target target, string folder)
{
    private string Journal => Path.Combine(folder, target.Fingerprint + ".dpapi");
    private string Transaction => payload.Sha256[..32].ToLowerInvariant();

    private static async Task<JsonElement> SnapshotAsync(RemoteClient client, CancellationToken ct) =>
        RemoteClient.Require(await client.CallAsync("update.snapshot", ct: ct, seconds: 30));

    private static ExecutableSnapshot Agent(JsonElement snapshot) =>
        snapshot.GetProperty("agent").Deserialize<ExecutableSnapshot>(Json.Options) ?? throw new InvalidDataException();

    private async Task TransferAsync(CancellationToken ct)
    {
        var client = relay.LegacyClient(target, payload.Sha256);
        await client.AdminRequestAsync("admin.connect", ct);
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var renewal = relay.RenewAsync(target, lifetime.Token);
        try
        {
            var snapshot = await SnapshotAsync(client, ct);
            UpdatePolicy.RequirePinnedPublisher(Agent(snapshot), payload.SignerThumbprint);
            if (!snapshot.GetProperty("requiresUpdateAdmin").GetBoolean()) throw new UnauthorizedAccessException();
            var commit = await AgentUpdateClient.TransferAndCommitAsync(client, payload, snapshot, ct);
            var grant = new UpdateReconnectGrant(commit.Str("reconnectTicket"),
                commit.GetProperty("reconnectExpiresUtc").GetDateTimeOffset());
            if (commit.Str("transactionId") != Transaction) throw new InvalidDataException();
            Vault.Save(Journal, JsonSerializer.SerializeToUtf8Bytes(grant, Json.Options));
        }
        finally
        {
            lifetime.Cancel();
            try { await renewal; } catch (Exception) when (lifetime.IsCancellationRequested) { }
            // An update.release at this point would cancel the committed replacement.
            await client.CloseHeartbeatChannelAsync();
        }
    }

    private async Task FinishAsync(Peer peer, CancellationToken ct)
    {
        // The replacement rejects the unbound old session. Start a new signed admin session
        // on its new, device-authenticated invitation, then prove the original broker ticket.
        var client = new RemoteClient(new Connection(peer.SupportId, 443, target.Fingerprint, "", settings.RelayUrl),
            payload.Sha256) { SavedRoutesOnly = true };
        await client.AdminRequestAsync("admin.connect", ct);
        bool confirmed = false;
        try
        {
            var snapshot = await SnapshotAsync(client, ct);
            AgentUpdateClient.RequireUpdatePlatform(snapshot);
            UpdatePolicy.RequireExactControllerBinary(payload, Agent(snapshot));
            UpdatePolicy.RequirePinnedPublisher(Agent(snapshot), payload.SignerThumbprint);
            var transaction = snapshot.GetProperty("transaction");
            if (transaction.GetProperty("active").GetBoolean())
            {
                if (transaction.Str("transactionId") != Transaction || !File.Exists(Journal))
                    throw new InvalidOperationException("No matching migration transaction.");
                var grant = JsonSerializer.Deserialize<UpdateReconnectGrant>(Vault.Read(Journal), Json.Options)!;
                while (true)
                {
                    if (grant.ExpiresUtc <= DateTimeOffset.UtcNow) throw new TimeoutException();
                    var health = RemoteClient.Require(await client.CallAsync("update.health",
                        new { transactionId = Transaction, grant.Ticket }, ct, seconds: 45));
                    if (health.GetProperty("ready").GetBoolean())
                    {
                        if (!health.GetProperty("ticketAccepted").GetBoolean() ||
                            !UpdatePolicy.FixedHexEquals(health.Str("actualRunningSha256"), payload.Sha256))
                            throw new InvalidDataException();
                        break;
                    }
                    await Task.Delay(750, ct);
                }
            }
            RemoteClient.Require(await client.CallAsync("update.confirm",
                new { sha256 = payload.Sha256, transactionId = Transaction }, ct, seconds: 30));
            confirmed = true;
            RemoteClient.Require(await client.CallAsync("platform.ensureCurrent", ct: ct,
                seconds: SupportOperationTimeouts.ServiceRefreshSeconds));
            var final = await SnapshotAsync(client, ct);
            AgentUpdateClient.RequireUpdatePlatform(final);
            UpdatePolicy.RequireExactControllerBinary(payload, Agent(final));
            if (final.GetProperty("transaction").GetProperty("active").GetBoolean() ||
                UpdatePolicy.ReleaseVersion(final.Str("serviceVersion")) != UpdatePolicy.ReleaseVersion(payload.FileVersion))
                throw new InvalidOperationException("Waiting for the desktop service refresh.");
        }
        finally
        {
            if (confirmed) await client.ReleaseUpdateAsync(ct);
            else await client.CloseHeartbeatChannelAsync();
        }
        await relay.CompleteAsync(target.Fingerprint, ct);
        File.Delete(Journal);
    }

    internal async Task<bool> RunAsync(CancellationToken ct)
    {
        if (!target.Signed)
        {
            if (target.SessionId == null) return false;
            await TransferAsync(ct);
        }
        var waitUntil = DateTimeOffset.UtcNow.AddMinutes(4);
        do
        {
            var peer = (await settings.FindAsync(ct)).SingleOrDefault(p => p.Fingerprint == target.Fingerprint && !p.IsAndroid);
            if (peer != null) { await FinishAsync(peer, ct); return true; }
            if (target.Signed) return false;
            await Task.Delay(2000, ct);
        } while (DateTimeOffset.UtcNow < waitUntil);
        return false;
    }
}
