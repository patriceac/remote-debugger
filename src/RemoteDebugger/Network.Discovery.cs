using System.Buffers.Binary;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using UdpClient = RemoteDebugger.NativeUdp;
#endif

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private enum ChallengeOp { CanIssue, Issue, Pending, Matches, Consume }

#if RD_NATIVE_DESKTOP
    private sealed class DiscoveryChallenges : SafeHandle
    {
        private delegate nint Create();
        private delegate int Advance(DiscoveryChallenges table, ChallengeOp op, ulong source, long now,
            [MarshalAs(UnmanagedType.LPWStr)] string? nonce, int length);
        private delegate void Free(nint table);
        private static readonly Create OpenTable = NativeFrames.Export<Create>("rd_discovery_open");
        private static readonly Advance Apply = NativeFrames.Export<Advance>("rd_discovery_step");
        private static readonly Free FreeTable = NativeFrames.Export<Free>("rd_discovery_close");

        internal DiscoveryChallenges() : base(0, true) => SetHandle(OpenTable());
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { FreeTable(handle); return true; }
        internal bool Step(ChallengeOp op, ulong source, long now, string? nonce = null) =>
            Apply(this, op, source, now, nonce, nonce?.Length ?? 0) == 1;
    }
#else
    private sealed class DiscoveryChallenges : IDisposable
    {
        private readonly Dictionary<ulong, (string Nonce, long Expires)> pending = new();
        public void Dispose() => pending.Clear();

        internal bool Step(ChallengeOp op, ulong source, long now, string? nonce = null)
        {
            if (op == ChallengeOp.CanIssue)
            {
                foreach (ulong expired in pending.Where(p => p.Value.Expires < now).Select(p => p.Key).ToArray())
                    pending.Remove(expired);
                return pending.Count < 128;
            }
            if (op == ChallengeOp.Issue && nonce != null && pending.Count < 128)
            {
                pending[source] = (nonce, now + 10 * TimeSpan.TicksPerSecond);
                return true;
            }
            if (!pending.TryGetValue(source, out var challenge) || challenge.Expires < now) return false;
            return op == ChallengeOp.Pending || nonce == challenge.Nonce &&
                (op == ChallengeOp.Matches || op == ChallengeOp.Consume && pending.Remove(source));
        }
    }
#endif

    private async Task DiscoverAsync(UdpClient activeDiscovery)
    {
        using var challenges = new DiscoveryChallenges();
        while (!stop.IsCancellationRequested)
        {
            try
            {
                var r = await activeDiscovery.ReceiveAsync(stop.Token);
                if (!SupportEnabled || r.Buffer.Length > 2048) continue;
                // Both the loopback and LAN listeners use IPv4. Include the UDP source port.
                if (r.RemoteEndPoint.AddressFamily != AddressFamily.InterNetwork) continue;
                ulong endpoint = (ulong)BinaryPrimitives.ReadUInt32BigEndian(r.RemoteEndPoint.Address.GetAddressBytes()) << 16 |
                    (ushort)r.RemoteEndPoint.Port;
                if (r.Buffer.Length == Discovery.Query.Length && Encoding.UTF8.GetString(r.Buffer) == Discovery.Query)
                {
                    if (!challenges.Step(ChallengeOp.CanIssue, endpoint, DateTimeOffset.UtcNow.UtcTicks)) continue;
                    string nonce = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
                    if (!challenges.Step(ChallengeOp.Issue, endpoint, DateTimeOffset.UtcNow.UtcTicks, nonce)) continue;
                    await activeDiscovery.SendAsync(JsonSerializer.SerializeToUtf8Bytes(new { nonce }), r.RemoteEndPoint, stop.Token);
                    continue;
                }
                // Expiry is evaluated at receipt, before deserialization and signature checks.
                long received = DateTimeOffset.UtcNow.UtcTicks;
                if (!challenges.Step(ChallengeOp.Pending, endpoint, received)) continue;
                try
                {
                    var proof = JsonSerializer.Deserialize<Discovery.Authorization>(r.Buffer, Json.Options);
                    if (proof == null || !challenges.Step(ChallengeOp.Matches, endpoint, received, proof.Nonce) ||
                        proof.Mobile != null && privateProfile == null) continue;
                    if (proof.Mobile == null)
                        UpdateAdminProof.Verify(proof.Proof ?? "", proof.Nonce, Discovery.Identity, "support.discover", proof.Binary ?? "");
                    else
                        UpdateAdminProof.VerifyMobile(proof.Proof ?? "", proof.Nonce, Discovery.Identity, "support.discover", proof.Binary ?? "", proof.Mobile, DateTimeOffset.UtcNow, privateProfile!.GroupId);
                    if (!challenges.Step(ChallengeOp.Consume, endpoint, received, proof.Nonce)) continue;
                    if (privateProfile != null && (!ValidPrivateIdentity(proof.Discovery) ||
                        !await PrivateAccess.DiscoveryAllowedAsync(securityRoot, privateProfile, Fingerprint,
                            proof.Mobile?.PublicKey, proof.Discovery!, stop.Token))) continue;
                    if (!SupportEnabled) continue;
                    await activeDiscovery.SendAsync(JsonSerializer.SerializeToUtf8Bytes(
                        new { nonce = proof.Nonce, peer = new Peer(Environment.MachineName, "", Port, Fingerprint, Internet?.SupportId ?? "") }, Json.Options),
                        r.RemoteEndPoint, stop.Token);
                }
                catch (Exception ex) when (ex is JsonException or UnauthorizedAccessException or ArgumentException or CryptographicException or
                    FormatException or System.Net.Http.HttpRequestException or IOException || ex is OperationCanceledException && !stop.IsCancellationRequested) { }
            }
            catch (SocketException ex) when (Discovery.PeerClosed(ex)) { }
            catch (Exception ex) when (ex is OperationCanceledException or ObjectDisposedException or SocketException) { return; }
        }
    }
}
