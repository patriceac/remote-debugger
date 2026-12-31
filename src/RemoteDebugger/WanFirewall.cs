using System.Net;
using System.Net.NetworkInformation;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

internal static class WanFirewall
{
#if !RD_NATIVE_DESKTOP
    private const string RuleName = "Remote Debugger - Temporary WAN TCP";
    private const int PrivateProfile = 2; // NET_FW_PROFILE2_PRIVATE
#endif
    internal const int ReceiverPort = 45832, CallbackPort = 45834;
    private static readonly object Gate = new();
    private static Stream? owner;

    internal static async Task<Stream> OpenAsync(IPAddress local, IPAddress controller, bool phoneCallback, CancellationToken ct)
    {
        var pipe = await SupportPlatform.OpenBrokerPipeAsync(ct);
        try
        {
            var args = phoneCallback
                ? Json.Element(new { local = local.ToString(), controller = controller.ToString(), phoneCallback = true })
                : Json.Element(new { local = local.ToString(), controller = controller.ToString() });
            var request = new Request(Guid.NewGuid().ToString(), "", "firewall.wan.open", args);
            await Wire.WriteAsync(pipe, request, ct);
            var reply = await Wire.ReadAsync<Reply>(pipe, ct);
            if (reply.Id != request.Id || !reply.Ok) throw new IOException(reply.Message ?? "WAN firewall lease unavailable.");
            return pipe;
        }
        catch { pipe.Dispose(); throw; }
    }

    // The verified interactive caller can request a purpose, never a port or port range.
    internal static int LeasePort(JsonElement args, bool nativeStandby)
    {
#if RD_NATIVE_DESKTOP
        return NativeFirewall.LeasePort(args, nativeStandby);
#else
        if (args.EnumerateObject().Any(p => p.Name is not ("local" or "controller" or "phoneCallback")))
            throw new ArgumentException("Unexpected WAN lease parameter.");
        if (!args.TryGetProperty("phoneCallback", out var callback)) return ReceiverPort;
        if (!nativeStandby || callback.ValueKind != JsonValueKind.True)
            throw new ArgumentException("Dedicated phone callbacks require native standby.");
        return CallbackPort;
#endif
    }

    internal static async Task ServeAsync(Stream pipe, Request request, string applicationPath, CancellationToken lifetime)
    {
        if (!IPAddress.TryParse(request.Args.Str("local"), out var local) || !AutomaticWan.IsPrivate(local) ||
            !IPAddress.TryParse(request.Args.Str("controller"), out var controller) || !AutomaticWan.IsPublic(controller))
            throw new ArgumentException("Expected a private local IPv4 address and one public controller IPv4 address.");
        int port = LeasePort(request.Args, NativeStandby.Installed);
        try
        {
            lock (Gate)
            {
                lifetime.ThrowIfCancellationRequested();
                if (owner != null) throw new InvalidOperationException("Another WAN firewall lease is active.");
                owner = pipe;
                try { Add(applicationPath, local, controller, port); }
                catch (Exception ex) { throw new InvalidOperationException("Cannot authorize the WAN firewall lease.", ex); }
            }
            await Wire.WriteAsync(pipe, Reply.Success(request.Id, new { ready = true }), lifetime);
            // EOF, service shutdown or any further input ends the lease.
            await pipe.ReadAsync(new byte[1], lifetime);
        }
        finally { Remove(pipe); }
    }

#if RD_NATIVE_DESKTOP
    private static void Add(string applicationPath, IPAddress local, IPAddress controller, int port) =>
        NativeFirewall.Add(applicationPath, local, controller, port);
#else
    private static dynamic Create(string progId) => Activator.CreateInstance(Type.GetTypeFromProgID(progId, throwOnError: true)!)!;

    private static void Add(string applicationPath, IPAddress local, IPAddress controller, int port)
    {
        var adapter = NetworkInterface.GetAllNetworkInterfaces().Where(n => n.OperationalStatus == OperationalStatus.Up)
            .Select(n => n.GetIPProperties()).Single(n => n.UnicastAddresses.Any(a => a.Address.Equals(local)));
        int index = adapter.GetIPv4Properties().Index;
        // Windows may have Private and Public adapters active simultaneously.
        dynamic cim = Create("WbemScripting.SWbemLocator").ConnectServer(".", @"root\StandardCimv2");
        string query = $"SELECT InterfaceIndex FROM MSFT_NetConnectionProfile WHERE InterfaceIndex = {index} AND NetworkCategory = 1 AND IPv4Connectivity > 0";
        dynamic policy = Create("HNetCfg.FwPolicy2");
        if (cim.ExecQuery(query).Count != 1 || !policy.FirewallEnabled[PrivateProfile] || policy.DefaultInboundAction[PrivateProfile] != 0)
            throw new UnauthorizedAccessException("Automatic WAN requires an active Private network with inbound filtering.");

        dynamic rule = Create("HNetCfg.FWRule");
        rule.Name = RuleName;
        rule.ApplicationName = applicationPath;
        rule.Profiles = PrivateProfile;
        rule.Direction = 1; // NET_FW_RULE_DIR_IN
        rule.Protocol = 6;
        rule.LocalPorts = port.ToString(System.Globalization.CultureInfo.InvariantCulture);
        rule.LocalAddresses = local.ToString();
        rule.RemoteAddresses = controller.ToString();
        rule.Action = 1; // NET_FW_ACTION_ALLOW
        rule.Enabled = true;
        policy.Rules.Remove(RuleName);
        policy.Rules.Add(rule);
    }
#endif

    internal static void Remove(Stream? pipe = null)
    {
        lock (Gate)
        {
            if (pipe != null && !ReferenceEquals(owner, pipe)) return;
            owner = null;
#if RD_NATIVE_DESKTOP
            try { NativeFirewall.Remove(); }
#else
            try { Create("HNetCfg.FwPolicy2").Rules.Remove(RuleName); }
#endif
            catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex); }
        }
    }
}
