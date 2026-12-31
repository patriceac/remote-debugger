using System.Net;
using System.Net.Sockets;
using System.Net.Http;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using RelaySocket = RemoteDebugger.NativeWebSocket;
#else
using RelaySocket = System.Net.WebSockets.ClientWebSocket;
#endif

namespace RemoteDebugger;

public sealed record InternetSettings(string RelayUrl,
    [property: System.Text.Json.Serialization.JsonIgnore(Condition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull)] string? AccessKey = null,
    [property: System.Text.Json.Serialization.JsonIgnore(Condition = System.Text.Json.Serialization.JsonIgnoreCondition.WhenWritingNull)] string? PairingKey = null,
    string SecurityId = "", string GroupId = "")
{
    [System.Text.Json.Serialization.JsonIgnore]
    public bool IsProtected => Guid.TryParseExact(SecurityId, "N", out _) && PairingExchange.ValidHash(GroupId);

    // The group identifier is public and grants no access.
    public InternetSettings WithoutSecrets()
    {
        var clean = this;
        if (AccessKey != null || PairingKey != null)
        {
            if (!PairingExchange.ValidHash(AccessKey) || !PairingExchange.ValidHash(PairingKey))
                throw new ArgumentException(UiText.InternetSetupRequired);
            var group = Safety.Hash(AccessKey!.ToUpperInvariant());
            if (!string.IsNullOrEmpty(GroupId) && GroupId != group) throw new ArgumentException(UiText.InternetSetupRequired);
            clean = this with { GroupId = group, AccessKey = null, PairingKey = null };
        }
        clean.Validate();
        return clean;
    }

#if !RD_NATIVE_DESKTOP
    private sealed record OnlineClient(string Id, string Name, string Fingerprint = "");
#endif

    public async Task<List<Peer>> FindAsync(CancellationToken ct = default, string? controllerRoot = null)
    {
        Validate();
        using var http = RdHttp.Create(TimeSpan.FromSeconds(10), 16384);
        using var request = new HttpRequestMessage(HttpMethod.Get, new Uri(new Uri(RelayUrl), "/v1/clients"));
        DeviceProof.Authorize(request, [], controllerRoot ?? Vault.DefaultRoot, this);
        using var response = await http.SendAsync(request, ct).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
#if RD_NATIVE_DESKTOP
        return PeerDiscovery.Relay(await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false));
#else
        var clients = JsonSerializer.Deserialize<List<OnlineClient>>(await response.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false), Json.Options)
            ?? throw new IOException("Invalid device list.");
        if (clients.Count > 32 || clients.Any(c => string.IsNullOrWhiteSpace(c.Name) || c.Name.Length > 128 || c.Name.Any(char.IsControl)))
            throw new IOException("Invalid device list.");
        return clients.Select(c =>
        {
            string supportId = DisplayId(SessionId(c.Id));
            string platform = c.Name.EndsWith(" (Android)", StringComparison.Ordinal) ? "android" : "";
            return new Peer(c.Name, supportId, 443, PairingExchange.ValidHash(c.Fingerprint) ? c.Fingerprint.ToUpperInvariant() : "", supportId, platform);
        }).ToList();
#endif
    }

    private static InternetSettings? ReadStored(string root)
    {
        string path = Path.Combine(root, "internet.dpapi");
        if (!File.Exists(path)) return null;
        return JsonSerializer.Deserialize<InternetSettings>(Vault.Read(path), Json.Options)
            ?? throw new IOException("Invalid internet settings.");
    }

    // The previous executable must still be able to read its own profile during a trial.
    public static InternetSettings? Load(string root) => ReadStored(root)?.WithoutSecrets();

    internal static void CommitMigration(string root)
    {
        if (UpdateTrial.IsPending || ReadStored(root) is not { } settings) return;
        var current = settings.WithoutSecrets();
        if (current != settings)
        {
            // Legacy grants do not identify their controller and may carry the retired bearer.
            RemoteClient.ForgetGrant(root, saved => !string.IsNullOrEmpty(saved.RelayUrl));
            current.Save(root);
        }
        // A crash after the atomic profile replacement may have interrupted cleanup.
        else SecurityMigrationStore.RetireLegacyMigration(root);
    }

    public void Validate()
    {
        if (!Uri.TryCreate(RelayUrl, UriKind.Absolute, out var uri) || uri.Scheme != "https" ||
            uri.AbsolutePath != "/" || uri.UserInfo.Length != 0 || uri.Query.Length != 0 || uri.Fragment.Length != 0)
            throw new ArgumentException("The relay must be an HTTPS origin without a path or credentials.");
        if (!IsProtected || AccessKey != null || PairingKey != null) throw new ArgumentException(UiText.InternetSetupRequired);
    }

#if !RD_NATIVE_DESKTOP
    public static void Import(string file, string root)
    {
        if (new FileInfo(file).Length > ProtectedSetup.MaximumBytes) throw new IOException("Internet setup file is too large.");
        byte[] bytes = File.ReadAllBytes(file);
        using var document = JsonDocument.Parse(bytes);
        if (document.RootElement.Str("format") == NetworkProfile.Kind)
        {
            JsonSerializer.Deserialize<NetworkProfile>(bytes, Json.Options)!.Import(root);
            return;
        }
        if (document.RootElement.TryGetProperty("format", out _))
        {
            var envelope = ProtectedSetup.Read(bytes);
            // Installing an update with the same profile must not prompt again.
            if (Load(root) is { } current && current.SecurityId == envelope.ProfileId && !PrivateAccess.IsRemoved(root, current)) return;
            Directory.CreateDirectory(root);
            File.WriteAllBytes(Path.Combine(root, "internet.pending.rdrelay"), bytes);
            return;
        }
        throw new ArgumentException("Use an encrypted private setup file.");
    }
#endif

    public void Save(string root)
    {
        Vault.Save(Path.Combine(root, "internet.dpapi"), JsonSerializer.SerializeToUtf8Bytes(WithoutSecrets(), Json.Options));
        SecurityMigrationStore.RetireLegacyMigration(root);
    }

    public static bool IsSupportId(string value) => value.Trim().StartsWith("RD-", StringComparison.OrdinalIgnoreCase);
    internal static bool ValidId(string id, int expected) =>
#if RD_NATIVE_DESKTOP
        NativeNetwork.ValidId(id, expected);
#else
        id.Length == expected && id.All(Uri.IsHexDigit);
#endif
    public static string SessionId(string value)
    {
        string id = value.Trim().Replace("-", "").ToUpperInvariant();
        if (id.StartsWith("RD", StringComparison.Ordinal)) id = id[2..];
        if (!ValidId(id, 16)) throw new ArgumentException("Invalid support ID.");
        return id;
    }
    public static string DisplayId(string id) => "RD-" + string.Join("-", Enumerable.Range(0, 4).Select(i => id.Substring(i * 4, 4)));

    public static Connection Target(string address, int port, string fingerprint, string root)
    {
        if (!IsSupportId(address)) return new(address, port, fingerprint, "");
        var settings = Load(root) ?? throw new InvalidOperationException(UiText.InternetSetupRequired);
        return new(DisplayId(SessionId(address)), 443, fingerprint, "", settings.RelayUrl,
            WanEndpoint: DeviceWanAddress.Load(root, fingerprint));
    }

    internal static Connection Target(Peer peer, string root)
    {
        if (!peer.HasEndpoint) throw new InvalidOperationException(UiText.DeviceOffline);
        if (peer.SupportId.Length == 0 || IsSupportId(peer.Host))
            return Target(peer.Host, peer.Port, peer.Fingerprint, root) with { Platform = peer.Platform };
        var settings = Load(root);
        return settings == null ? new(peer.Host, peer.Port, peer.Fingerprint, "", Platform: peer.Platform)
            : new(peer.SupportId, 443, peer.Fingerprint, "", settings.RelayUrl, peer.Host, peer.Port,
                DeviceWanAddress.Load(root, peer.Fingerprint), peer.Platform);
    }

    internal RelaySocket Socket(Uri uri, string root, string? sessionKey = null,
        Dictionary<string, string>? additional = null)
    {
        Validate();
        var headers = DeviceProof.Sign(root, "GET", uri.PathAndQuery, [], sessionKey);
        if (sessionKey != null) headers.Add("X-Session-Key", sessionKey);
        if (additional != null)
            foreach (var header in additional) headers.Add(header.Key, header.Value);
#if RD_NATIVE_DESKTOP
        return new NativeWebSocket(headers);
#else
        var socket = new ClientWebSocket();
        foreach (var header in headers) socket.Options.SetRequestHeader(header.Key, header.Value);
        socket.Options.KeepAliveInterval = TimeSpan.FromSeconds(20);
        return socket;
#endif
    }
    internal Dictionary<string, string> ControllerHeaders(string path, string root)
    {
        var authority = new UpdateAdminStore(root);
        authority.RequireController();
        string time = DateTimeOffset.UtcNow.ToUnixTimeSeconds().ToString(System.Globalization.CultureInfo.InvariantCulture);
        string nonce = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        return new()
        {
            ["X-Controller-Time"] = time,
            ["X-Controller-Nonce"] = nonce,
            ["X-Controller-Proof"] = authority.Sign(nonce, GroupId, "support.relay", Safety.Hash(time + "\n" + path))
        };
    }
    internal Uri Address(string id, string suffix) => new(new UriBuilder(RelayUrl) { Scheme = "wss", Port = new Uri(RelayUrl).Port,
        Path = "/v1/sessions/" + SessionId(id) + "/" + suffix }.Uri.AbsoluteUri);
}

public static class ConnectionTransport
{
    public static async Task<Stream> OpenAsync(Connection target, CancellationToken ct, string? controllerRoot = null)
    {
        if (target.DirectHost.Length > 0)
        {
            return await OpenTcpAsync(target.DirectHost, target.DirectPort, ct).ConfigureAwait(false);
        }
        if (target.RelayUrl.Length == 0) return await OpenTcpAsync(target.Host, target.Port, ct).ConfigureAwait(false);
        return await OpenRelayAsync(target, ct, controllerRoot ?? Vault.DefaultRoot).ConfigureAwait(false);
    }

    private static async Task<Stream> OpenTcpAsync(string host, int port, CancellationToken ct)
    {
#if RD_NATIVE_DESKTOP
        return await NativeTcp.ConnectAsync(host, port, ct).ConfigureAwait(false);
#else
        var tcp = new TcpClient { NoDelay = true };
        try
        {
            // The agent listens on IPv4; do not spend the direct-route deadline
            // attempting an IPv6 address returned first for a dual-stack name.
            var addresses = await Dns.GetHostAddressesAsync(host, AddressFamily.InterNetwork, ct).ConfigureAwait(false);
            await tcp.ConnectAsync(addresses, port, ct).ConfigureAwait(false);
            return tcp.GetStream();
        }
        catch { tcp.Dispose(); throw; }
#endif
    }

    private static async Task<Stream> OpenRelayAsync(Connection target, CancellationToken ct, string controllerRoot)
    {
        var settings = InternetSettings.Load(controllerRoot);
        if (settings == null || new Uri(settings.RelayUrl) != new Uri(target.RelayUrl))
            throw new IOException(UiText.InternetSetupRequired);
        var address = settings.Address(target.Host, "connect");
        var socket = settings.Socket(address, controllerRoot, additional: settings.ControllerHeaders(address.PathAndQuery, controllerRoot));
        try
        {
            await socket.ConnectAsync(address, ct).ConfigureAwait(false);
            string ready = await WebSocketStream.ReadTextAsync(socket, ct).ConfigureAwait(false);
            if (ready != "ready") throw new IOException("Internet session unavailable.");
            return new WebSocketStream(socket);
        }
        catch (WebSocketException ex) { socket.Dispose(); throw new IOException("Internet session unavailable.", ex); }
        catch { socket.Dispose(); throw; }
    }
}

// Carries opaque inner TLS records. Outer WSS authenticates the hosting service;
// existing endpoint TLS/J-PAKE independently authenticates and encrypts the PC.
public sealed class WebSocketStream(WebSocket socket) : Stream
{
    internal string ControllerIp { get; init; } = "";
    private int disposed;
    private long writeWindow = System.Diagnostics.Stopwatch.GetTimestamp();
    private int writeBytes;
    private readonly SemaphoreSlim writeGate = new(1, 1);
    private byte[]? writeBuffer;
    private int bufferedBytes;
    internal void EnableWriteBuffering() => writeBuffer ??= new byte[65536];
    public override bool CanRead => true;
    public override bool CanWrite => true;
    public override bool CanSeek => false;
    public override long Length => throw new NotSupportedException();
    public override long Position { get => throw new NotSupportedException(); set => throw new NotSupportedException(); }
    public override void Flush() => FlushAsync(CancellationToken.None).GetAwaiter().GetResult();
    public override async Task FlushAsync(CancellationToken cancellationToken)
    {
        await writeGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try { await FlushBufferAsync(cancellationToken).ConfigureAwait(false); }
        finally { writeGate.Release(); }
    }
    private async Task FlushBufferAsync(CancellationToken ct)
    {
        if (bufferedBytes == 0) return;
        await SendRecordAsync(writeBuffer!.AsMemory(0, bufferedBytes), ct).ConfigureAwait(false);
        bufferedBytes = 0;
    }
    public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
    public override void SetLength(long value) => throw new NotSupportedException();
    public override int Read(byte[] buffer, int offset, int count) => ReadAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
    public override void Write(byte[] buffer, int offset, int count) => WriteAsync(buffer.AsMemory(offset, count)).AsTask().GetAwaiter().GetResult();
    public override Task<int> ReadAsync(byte[] buffer, int offset, int count, CancellationToken ct) => ReadAsync(buffer.AsMemory(offset, count), ct).AsTask();
    public override Task WriteAsync(byte[] buffer, int offset, int count, CancellationToken ct) => WriteAsync(buffer.AsMemory(offset, count), ct).AsTask();
    public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken ct = default)
    {
        if (buffer.Length == 0) return 0;
        // A concurrent sender may already be blocked on the remote reader.
        // Flush pending small writes without waiting behind that sender.
        if (writeGate.Wait(0))
        {
            try { await FlushBufferAsync(ct).ConfigureAwait(false); }
            finally { writeGate.Release(); }
        }
        try
        {
            while (true)
            {
                var result = await socket.ReceiveAsync(buffer, ct).ConfigureAwait(false);
                if (result.MessageType == WebSocketMessageType.Close) return 0;
                if (result.MessageType != WebSocketMessageType.Binary) throw new IOException("Invalid encrypted relay frame.");
                if (result.Count != 0) return result.Count;
            }
        }
        catch (WebSocketException ex) { throw new IOException("Internet connection interrupted.", ex); }
    }
    public override async ValueTask WriteAsync(ReadOnlyMemory<byte> buffer, CancellationToken ct = default)
    {
        await writeGate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            while (buffer.Length != 0)
            {
                int size = Math.Min(buffer.Length, 65536 - bufferedBytes);
                if (writeBuffer == null) await SendRecordAsync(buffer[..size], ct).ConfigureAwait(false);
                else
                {
                    buffer[..size].CopyTo(writeBuffer.AsMemory(bufferedBytes)); bufferedBytes += size;
                    if (bufferedBytes == writeBuffer.Length) await FlushBufferAsync(ct).ConfigureAwait(false);
                }
                buffer = buffer[size..];
            }
        }
        finally { writeGate.Release(); }
    }
    private async Task SendRecordAsync(ReadOnlyMemory<byte> buffer, CancellationToken ct)
    {
        // Leave headroom below the relay's 16 MiB/s disconnect limit.
        long delayTicks =
#if RD_NATIVE_DESKTOP
            NativeNetwork.RelayDelay(writeBytes, buffer.Length, System.Diagnostics.Stopwatch.GetElapsedTime(writeWindow).Ticks);
#else
            writeBytes + buffer.Length > 1024 * 1024
                ? Math.Max(0, TimeSpan.TicksPerMillisecond * 100 - System.Diagnostics.Stopwatch.GetElapsedTime(writeWindow).Ticks)
                : -1;
#endif
        if (delayTicks >= 0)
        {
            if (delayTicks > 0) await Task.Delay(TimeSpan.FromTicks(delayTicks), ct).ConfigureAwait(false);
            writeWindow = System.Diagnostics.Stopwatch.GetTimestamp(); writeBytes = 0;
        }
        try
        {
            await socket.SendAsync(buffer, WebSocketMessageType.Binary, true, ct).ConfigureAwait(false);
            writeBytes += buffer.Length;
        }
        catch (WebSocketException ex) { throw new IOException("Internet connection interrupted.", ex); }
    }
    protected override void Dispose(bool disposing)
    {
        if (disposing && Interlocked.Exchange(ref disposed, 1) == 0) { socket.Abort(); socket.Dispose(); }
        base.Dispose(disposing);
    }
    public override async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        try
        {
            // A normal WebSocket close is ordered after the last data frame.
            // Aborting immediately after a large TLS reply can discard its tail.
            if (socket.State is WebSocketState.Open or WebSocketState.CloseReceived)
            {
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(2));
                await FlushAsync(timeout.Token).ConfigureAwait(false);
                await socket.CloseAsync(WebSocketCloseStatus.NormalClosure, "", timeout.Token).ConfigureAwait(false);
            }
        }
        catch (Exception ex) when (ex is WebSocketException or IOException or OperationCanceledException or InvalidOperationException) { }
        finally { socket.Abort(); socket.Dispose(); GC.SuppressFinalize(this); }
    }
    internal static async Task<string> ReadTextAsync(WebSocket socket, CancellationToken ct)
    {
        byte[] buffer = new byte[2048]; int used = 0;
        while (true)
        {
            var result = await socket.ReceiveAsync(buffer.AsMemory(used), ct).ConfigureAwait(false);
            if (result.MessageType != WebSocketMessageType.Text) throw new IOException("Internet connection closed.");
            used += result.Count;
            if (result.EndOfMessage) return Encoding.UTF8.GetString(buffer, 0, used);
            if (used == buffer.Length) throw new IOException("Relay message is too large.");
        }
    }
}

public sealed partial class InternetAgent : IDisposable
{
    private sealed record Invitation(string Id, string Key);
    private sealed record Registration(string? Path, bool Wan, int Connect, int Pulse, int Idle, int Delay = 0);
    private readonly InternetSettings settings;
    private readonly string root;
    private readonly Invitation invitation;
    private readonly Func<Stream, Task> accept;
    private readonly string fingerprint;
    private readonly CancellationTokenSource stop = new();
    private volatile RelaySocket? control;
#if !RD_NATIVE_DESKTOP
    private readonly SemaphoreSlim channels = new(12);
    private volatile bool enabled = true;
    private volatile bool automaticWan;
    private volatile bool trialRegistration;
    private int failures;
    private long connectedAt;
#endif
    public string SupportId => InternetSettings.DisplayId(invitation.Id);
    public bool Connected { get; private set; }
    internal event Action? Removed;
    public string PublicIp { get; private set; } = "";
    public string Error { get; private set; } = "";
    public InternetAgent(string root, InternetSettings settings, bool resume, Func<Stream, Task> accept, string fingerprint = "")
    {
        this.root = root; this.settings = settings; this.accept = accept; this.fingerprint = fingerprint;
        SetAutomaticWan(AutomaticWan.Enabled(root) && !UnattendedSupport.IsWorker);
        string path = Path.Combine(root, "internet-invitation.dpapi");
        if ((resume || UpdateTrial.IsPending) && File.Exists(path))
            invitation = JsonSerializer.Deserialize<Invitation>(Vault.Read(path), Json.Options) ?? throw new IOException("Invalid saved internet invitation.");
        else
        {
            invitation = new(Convert.ToHexString(RandomNumberGenerator.GetBytes(8)), Convert.ToHexString(RandomNumberGenerator.GetBytes(32)));
            Vault.Save(path, JsonSerializer.SerializeToUtf8Bytes(invitation, Json.Options));
        }
    }
    public void Start() => _ = RunAsync();
#if !RD_NATIVE_DESKTOP
    internal void ReceiveFromStandby(NativeDelivery delivery)
    {
        Connected = enabled && delivery.Connected;
        PublicIp = delivery.PublicIp;
        if (enabled && !stop.IsCancellationRequested && delivery.Channel != null && channels.Wait(0))
            _ = OpenChannelAsync(delivery.Channel, delivery.ControllerIp ?? "");
    }
    internal void SetAutomaticWan(bool value)
    {
        if (value == automaticWan) return;
        automaticWan = value;
        control?.Abort(); // Refresh the idle registration before a new pairing.
    }
    public void SetEnabled(bool value)
    {
        enabled = value;
        if (!value) { Connected = false; control?.Abort(); }
    }
    private Registration Begin()
    {
        if (!enabled) return new(null, false, 0, 0, 0, 500);
        trialRegistration = UpdateTrial.IsPending;
        connectedAt = 0;
        return new(trialRegistration ? "trial-agent" : "agent", automaticWan, 20000, 20000, 50000);
    }
    private bool Current(Registration plan) => enabled && plan.Wan == automaticWan;
    private TimeSpan Closed()
    {
        Connected = false;
        if (connectedAt != 0 && Environment.TickCount64 - connectedAt >= 60000) failures = 0;
        return RetryDelay(failures = Math.Min(failures + 1, 10), Random.Shared.NextDouble());
    }
    private void Receive(string text)
    {
        if (text == "pong") return;
        if (text == "trial-committed") { trialRegistration = false; return; }
        using var message = JsonDocument.Parse(text); var data = message.RootElement;
        if (data.Str("type") == "registered") { PublicIp = data.Str("publicIp"); Connected = true; Error = ""; connectedAt = Environment.TickCount64; }
        else if (data.Str("type") == "open" && channels.Wait(0)) _ = OpenChannelAsync(data.Str("channel"), data.Str("controllerIp"));
    }
    private string[] Pulse() => trialRegistration && !UpdateTrial.IsPending ? ["ping", "commit-trial"] : ["ping"];
    private void Release() => channels.Release();
    public void Dispose() { stop.Cancel(); control?.Abort(); Connected = false; }
#endif
    private async Task RunAsync()
    {
        while (!stop.IsCancellationRequested)
        {
            Registration plan = Begin();
            if (plan.Path == null)
            {
                try { await Task.Delay(plan.Delay, stop.Token).ConfigureAwait(false); }
                catch (OperationCanceledException) { return; }
                continue;
            }
            TimeSpan retry;
            try
            {
                var address = settings.Address(invitation.Id, plan.Path);
                var headers = new Dictionary<string, string> { ["X-Computer-Name"] = Uri.EscapeDataString(Environment.MachineName) };
                if (plan.Wan) headers.Add("X-Automatic-WAN", "1");
                if (fingerprint.Length > 0) headers.Add("X-Computer-Fingerprint", fingerprint);
                using var socket = settings.Socket(address, root, invitation.Key, headers);
#if !RD_NATIVE_DESKTOP
                socket.Options.CollectHttpResponseDetails = settings.SecurityId.Length > 0;
#endif
                using var connect = CancellationTokenSource.CreateLinkedTokenSource(stop.Token); connect.CancelAfter(plan.Connect);
                control = socket;
                if (!Current(plan)) continue;
                try { await socket.ConnectAsync(address, connect.Token).ConfigureAwait(false); }
                catch (WebSocketException) when (settings.SecurityId.Length > 0 && socket.HttpStatusCode == HttpStatusCode.Gone && Removed != null)
                {
                    Removed.Invoke();
                    return;
                }
                using var heartbeat = CancellationTokenSource.CreateLinkedTokenSource(stop.Token);
                Task pulse = PulseAsync(socket, plan.Pulse, heartbeat.Token);
                try
                {
                    while (!stop.IsCancellationRequested)
                    {
                        using var idle = CancellationTokenSource.CreateLinkedTokenSource(stop.Token); idle.CancelAfter(plan.Idle);
                        Receive(await WebSocketStream.ReadTextAsync(socket, idle.Token).ConfigureAwait(false));
                    }
                }
                finally { heartbeat.Cancel(); try { await pulse.ConfigureAwait(false); } catch (OperationCanceledException) { } }
            }
            catch (Exception ex) when (ex is WebSocketException or IOException or OperationCanceledException or JsonException)
            { Error = ex is OperationCanceledException ? "Connection timed out" : ex.Message; }
            finally { control = null; retry = Closed(); }
            try { await Task.Delay(retry, stop.Token).ConfigureAwait(false); }
            catch (OperationCanceledException) { break; }
        }
    }
    internal static TimeSpan RetryDelay(int failures, double jitter) =>
#if RD_NATIVE_DESKTOP
        TimeSpan.FromSeconds(NativeNetwork.RelayRetry(failures, jitter));
#else
        TimeSpan.FromSeconds(Math.Min(300, Math.Pow(2, Math.Clamp((long)failures - 1, 0, 9))) * (0.8 + 0.2 * Math.Clamp(jitter, 0, 1)));
#endif
    private async Task PulseAsync(RelaySocket socket, int interval, CancellationToken ct)
    {
        while (true)
        {
            await Task.Delay(interval, ct).ConfigureAwait(false);
            foreach (var text in Pulse())
                await socket.SendAsync(Encoding.UTF8.GetBytes(text), WebSocketMessageType.Text, true, ct).ConfigureAwait(false);
        }
    }
    private async Task OpenChannelAsync(string channel, string controllerIp)
    {
        try
        {
            if (!InternetSettings.ValidId(channel, 32)) return;
            var address = settings.Address(invitation.Id, "channels/" + channel);
            var socket = settings.Socket(address, root, invitation.Key);
            await using var stream = new WebSocketStream(socket) { ControllerIp = controllerIp };
            using var connect = CancellationTokenSource.CreateLinkedTokenSource(stop.Token); connect.CancelAfter(TimeSpan.FromSeconds(20));
            await socket.ConnectAsync(address, connect.Token).ConfigureAwait(false);
            using var abort = stop.Token.Register(socket.Abort);
            await accept(stream).ConfigureAwait(false);
        }
        catch (Exception ex) when (ex is WebSocketException or IOException or OperationCanceledException) { /* Controller retry owns recovery. */ }
        finally { Release(); }
    }
}
