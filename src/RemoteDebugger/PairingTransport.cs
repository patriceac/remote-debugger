using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

public static class ExecutableIdentity
{
    private static readonly Lazy<string> runningHash = new(() => InstalledImages.ConnectionHash(
        Environment.ProcessPath ?? throw new IOException("No process executable."), InstalledImages.RecordPath,
        SupportPlatformPaths.ApplicationExecutable, SupportPlatformPaths.ServiceExecutable));
    public static string Sha256 => runningHash.Value;
}

internal static class PairingTransport
{
    public static async Task<Connection> PairAsync(Connection target, string code, CancellationToken ct, string? controllerRoot = null,
        Action<string, Exception>? routeFailed = null, string? consoleChangeId = null)
    {
        controllerRoot ??= Vault.DefaultRoot;
        new UpdateAdminStore(controllerRoot).RequireController();
        if (target.RelayUrl.Length > 0)
        {
            foreach (var endpoint in RemoteClient.PreferredDirectEndpoints(target))
            {
                using var attempt = CancellationTokenSource.CreateLinkedTokenSource(ct);
                attempt.CancelAfter(TimeSpan.FromSeconds(target.IsAndroid ? 60 : 5));
                try { return await PairOnceAsync(target with { DirectHost = endpoint.Host, DirectPort = endpoint.Port }, code, controllerRoot, attempt.Token, attempt, consoleChangeId).ConfigureAwait(false); }
                catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or SocketException or AuthenticationException or OperationCanceledException)
                {
                    routeFailed?.Invoke(RemoteClient.DirectRouteName(endpoint.Host), ex);
                }
            }
            target = target with { DirectHost = "", DirectPort = 0 };
        }
        return await PairOnceAsync(target, code, controllerRoot, ct, consoleChangeId: consoleChangeId).ConfigureAwait(false);
    }

    private static async Task<Connection> PairOnceAsync(Connection target, string code, string controllerRoot, CancellationToken ct,
        CancellationTokenSource? routeProbe = null, string? consoleChangeId = null)
    {
        if (!PairingExchange.ValidSecret(code) && InternetSettings.Load(controllerRoot) == null)
            throw new ArgumentException("Invalid pairing code.");
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(target.IsAndroid ? 60 : 30));
        using var connect = CancellationTokenSource.CreateLinkedTokenSource(deadline.Token);
        if (target.DirectHost.Length > 0) connect.CancelAfter(TimeSpan.FromSeconds(5));
        using var controllerCertificate = new UpdateAdminStore(controllerRoot).CreateClientCertificate();
        await using var transport = await ConnectionTransport.OpenAsync(target, connect.Token, controllerRoot).ConfigureAwait(false);
        string fingerprint = "";
        // This channel is provisional until the code exchange confirms its actual
        // certificate. No reusable credential or plaintext pairing code is sent.
#if RD_NATIVE_DESKTOP
        using var tls = new NativeTlsStream(transport, true, certificate =>
        {
            fingerprint = certificate.GetCertHashString(HashAlgorithmName.SHA256);
            return true;
        });
        await tls.AuthenticateAsync(controllerCertificate, false, deadline.Token).ConfigureAwait(false);
#else
        using var tls = new SslStream(transport, true, (_, certificate, _, _) =>
        {
            if (certificate == null) return false;
            fingerprint = Convert.ToHexString(SHA256.HashData(certificate.GetRawCertData()));
            return true;
        });
        await tls.AuthenticateAsClientAsync(new SslClientAuthenticationOptions {
            TargetHost = "RemoteDebugger", EnabledSslProtocols = SslProtocols.Tls12 | SslProtocols.Tls13,
            ClientCertificates = new X509CertificateCollection { controllerCertificate },
            LocalCertificateSelectionCallback = (_, _, _, _, _) => controllerCertificate,
            AllowRenegotiation = false
        }, deadline.Token).ConfigureAwait(false);
#endif
        if (target.Fingerprint.Length != 0 && !Safety.Equal(fingerprint, target.Fingerprint.ToUpperInvariant().Replace(":", "")))
            throw new AuthenticationException("The selected device's identity changed. Refresh discovery and pair again.");
        var access = new ControllerAccess();
        await access.RequireAsync(controllerRoot, fingerprint, deadline.Token).ConfigureAwait(false);
        new UpdateAdminStore(controllerRoot).WatchAuthority(tls, access, fingerprint);
        string? ticket = await PrivateAccess.GrantAsync(controllerRoot, fingerprint, deadline.Token).ConfigureAwait(false);
        using var exchange = new PairingExchange("controller", ticket ?? code, fingerprint, ExecutableIdentity.Sha256);
        string id = Guid.NewGuid().ToString();
        string binary = ExecutableIdentity.Sha256;
        var round = exchange.Round1();
        var args = consoleChangeId == null
            ? Json.Element(new { protocol = PairingExchange.Protocol, binarySha256 = binary, controllerName = Environment.MachineName, ticket, round })
            : Json.Element(new { protocol = PairingExchange.Protocol, binarySha256 = binary, controllerName = Environment.MachineName, ticket, round, consoleChangeId });
        await Wire.WriteAsync(tls, new Request(id, "", "pair.v2", args, BinarySha256: binary), deadline.Token).ConfigureAwait(false);
        var one = await ReadPairReplyAsync().ConfigureAwait(false);
        exchange.ReceiveRound1(one.Deserialize<PakeMessage>(Json.Options)!);
        await Wire.WriteAsync(tls, exchange.Round2(), deadline.Token).ConfigureAwait(false);
        exchange.ReceiveRound2(await Wire.ReadAsync<PakeMessage>(tls, deadline.Token).ConfigureAwait(false));
        await Wire.WriteAsync(tls, exchange.Round3(), deadline.Token).ConfigureAwait(false);
        exchange.ReceiveRound3(await Wire.ReadAsync<PakeMessage>(tls, deadline.Token).ConfigureAwait(false));
        await Wire.WriteAsync(tls, new { proof = exchange.Proof("controller") }, deadline.Token).ConfigureAwait(false);
        // The route worked. Leave the remainder of the handshake deadline for local consent.
        routeProbe?.CancelAfter(Timeout.InfiniteTimeSpan);
        var grant = await ReadPairReplyAsync().ConfigureAwait(false);
        string token = grant.Str("token");
        if (!PairingExchange.ValidHash(token) || !exchange.VerifyProof(grant.Str("proof"), "agent", token))
            throw new AuthenticationException("Pairing channel authentication failed.");
        return target with { Fingerprint = fingerprint, Token = token, Platform = grant.Str("platform") == "android" ? "android" : "" };

        async Task<JsonElement> ReadPairReplyAsync()
        {
            var reply = await Wire.ReadAsync<Reply>(tls, deadline.Token).ConfigureAwait(false);
#if RD_NATIVE_DESKTOP
            NativeRpc.Validate(id, reply);
#endif
            return RemoteClient.Require(reply);
        }
    }
    public static async Task<(string Token, string ControllerHash)> AcceptAsync(Stream tls, Request request,
        PairingGate gate, string fingerprint, Action<string, string> registerGrant, CancellationToken ct, string? ticket = null,
        Func<CancellationToken, Task<bool>>? approve = null)
    {
        if (request.Args.Str("protocol") != PairingExchange.Protocol || !PairingExchange.ValidHash(request.Args.Str("binarySha256")))
            throw new AuthenticationException("Unsupported pairing protocol. Update this installation.");
        string code = gate.BeginAttempt() ?? throw new AuthenticationException("Pairing is unavailable. Check the agent code and retry after its countdown.");
        string controllerHash = request.Args.Str("binarySha256").ToUpperInvariant();
        if (ticket != null && !PairingExchange.ValidHash(ticket)) throw new AuthenticationException("Invalid private grant.");
        using var exchange = new PairingExchange("agent", ticket ?? code, fingerprint, controllerHash);
        var first = exchange.Round1(); exchange.ReceiveRound1(request.Args.GetProperty("round").Deserialize<PakeMessage>(Json.Options)!);
        await Wire.WriteAsync(tls, Reply.Success(request.Id, first), ct).ConfigureAwait(false);
        var second = exchange.Round2(); exchange.ReceiveRound2(await Wire.ReadAsync<PakeMessage>(tls, ct).ConfigureAwait(false));
        await Wire.WriteAsync(tls, second, ct).ConfigureAwait(false);
        var third = exchange.Round3(); exchange.ReceiveRound3(await Wire.ReadAsync<PakeMessage>(tls, ct).ConfigureAwait(false));
        await Wire.WriteAsync(tls, third, ct).ConfigureAwait(false);
        var proof = await Wire.ReadAsync<JsonElement>(tls, ct).ConfigureAwait(false);
        if (!exchange.VerifyProof(proof.Str("proof"), "controller"))
            throw new AuthenticationException("Pairing code is incorrect or expired.");
        if (approve != null && !await approve(ct).ConfigureAwait(false))
        {
            await Wire.WriteAsync(tls, Reply.Failure(request.Id, "consent_required",
                "The active Windows user has not approved screen sharing."), ct).ConfigureAwait(false);
            throw new UnauthorizedAccessException("Screen sharing was not approved.");
        }
        if (!gate.CompleteAttempt(code))
            throw new AuthenticationException("Pairing code is incorrect or expired.");
        string token = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        registerGrant(token, controllerHash);
        await Wire.WriteAsync(tls, Reply.Success(request.Id, new { token, proof = exchange.Proof("agent", token) }), ct).ConfigureAwait(false);
        return (token, controllerHash);
    }
}
