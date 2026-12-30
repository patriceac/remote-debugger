using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static partial class SupportInstaller
{
    // Run as the original desktop user. The broker authenticates the installed
    // application and its user, and only this account can read the DPAPI identity.
    internal static async Task<int> CheckUpgradeAsync(string? profilePath)
    {
        try
        {
            if (!UpdateTrial.IsPending || !PathsEqual(Environment.ProcessPath!, SupportPlatformPaths.ApplicationExecutable))
                return 3;
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(90));
            var status = await SupportPlatform.GetStatusAsync(timeout.Token);
            if (!status.IdentityVerified || SupportPlatform.RequiresServiceRefresh(status,
                    typeof(Program).Assembly.GetName().Version!.ToString()))
                throw new InvalidOperationException("The candidate support service did not pass its readiness check.");

            return await CheckDesktopUpgradeAsync(Vault.DefaultRoot, profilePath, timeout.Token);
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 2; }
    }

    // The interactive check only needs its own Windows profile. Machine checks
    // can run separately under Setup when this account is not the broker owner.
    internal static async Task<int> CheckDesktopUpgradeAsync(string root, string? profilePath, CancellationToken ct)
    {
        try
        {
            if (profilePath != null)
            {
                if (new FileInfo(profilePath).Length > 16384) throw new InvalidDataException("Invalid installer profile.");
                var profile = JsonSerializer.Deserialize<NetworkProfile>(File.ReadAllBytes(profilePath), Json.Options)
                    ?? throw new InvalidDataException("Missing installer profile.");
                profile.ValidateUpgrade(root);
            }
            var settings = InternetSettings.Load(root);
            if (settings != null && AgentServer.StoredFingerprint(root) == null)
                throw new CryptographicException("Cannot read the existing device identity.");
            if (new UpdateAdminStore(root).IsAdmin && !AdminMaintenancePreference.Load(root) ||
                settings != null && PrivateAccess.IsRemoved(root, settings) ||
                File.Exists(new SecurityMigrationStore(root).PendingSetupPath)) return 0;

            // A never-started LAN installation does not yet have an identity.
            if (settings == null && !File.Exists(Path.Combine(root, "identity.pfx.dpapi"))) return 0;
            using var identity = AgentServer.LoadIdentity(root, forTls: true);
            await CheckUpgradeListenerAsync(identity, 45832, Discovery.Port, ct);
            return 0;
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 2; }
    }

    // Bind the production ports on loopback only. Starting a real support
    // session here would clear grants, publish an invitation and alter settings.
    internal static async Task CheckUpgradeListenerAsync(X509Certificate2 identity, int port, int discoveryPort, CancellationToken ct)
    {
        using var udp = new UdpClient(new IPEndPoint(IPAddress.Loopback, discoveryPort));
        using var listener = new TcpListener(IPAddress.Loopback, port);
        listener.Start();
        using var client = new TcpClient(AddressFamily.InterNetwork);
        await client.ConnectAsync((IPEndPoint)listener.LocalEndpoint, ct);
        using var accepted = await listener.AcceptTcpClientAsync(ct);
        if (!Equals(client.Client.LocalEndPoint, accepted.Client.RemoteEndPoint))
            throw new InvalidOperationException("The loopback test did not reach its own listener.");
        using var server = new SslStream(accepted.GetStream());
        using var peer = new SslStream(client.GetStream(), false, (_, cert, _, _) =>
            cert != null && cert.GetCertHashString(HashAlgorithmName.SHA256) == identity.GetCertHashString(HashAlgorithmName.SHA256));
        const SslProtocols protocols = SslProtocols.Tls12 | SslProtocols.Tls13;
        await Task.WhenAll(
            server.AuthenticateAsServerAsync(new SslServerAuthenticationOptions { ServerCertificate = identity, EnabledSslProtocols = protocols }, ct),
            peer.AuthenticateAsClientAsync(new SslClientAuthenticationOptions { TargetHost = "RemoteDebugger", EnabledSslProtocols = protocols }, ct));
        var nonce = RandomNumberGenerator.GetBytes(16);
        await server.WriteAsync(nonce, ct);
        var received = new byte[nonce.Length];
        await peer.ReadExactlyAsync(received, ct);
        if (!nonce.AsSpan().SequenceEqual(received)) throw new IOException("The candidate TLS check failed.");
    }
}
