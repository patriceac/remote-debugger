#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.Net;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Text;
using static RemoteDebugger.NativeFrames;

namespace RemoteDebugger;

internal static class NativeNetwork
{
    internal delegate int Schedule(int value);
    internal delegate long Delay(int sent, int next, long elapsedTicks);
    internal delegate double Backoff(int failures, double jitter);
    private delegate int RelayId([MarshalAs(UnmanagedType.LPWStr)] string text, int length, int expected);
    private delegate int Fault([MarshalAs(UnmanagedType.LPWStr)] string action, int actionLength,
        [MarshalAs(UnmanagedType.LPWStr)] string code, int codeLength);
    private delegate int Classify(uint ip);
    private delegate int CheckLink(byte[] address, int length);
    private delegate int Addresses(uint a, uint b, uint c);
    private delegate int Discovery(byte[] packet, int size, out int offset);
    private delegate int Datagram([Out] byte[] packet, int size, uint local, ushort port, int seconds,
        uint suggested, ushort mapped, byte[]? nonce, int nonceSize);
    private delegate int Response(byte[] request, int size, byte[]? reply, int length);

    internal static readonly Schedule RenewalSeconds = Export<Schedule>("rd_network_renewal");
    internal static readonly Schedule RetrySeconds = Export<Schedule>("rd_network_retry");
    internal static readonly Delay RelayDelay = Export<Delay>("rd_network_relay_delay");
    internal static readonly Backoff RelayRetry = Export<Backoff>("rd_network_relay_retry");
    private static readonly RelayId CheckId = Export<RelayId>("rd_network_relay_id");
    private static readonly Fault FaultCode = Export<Fault>("rd_network_upnp_fault");
    private static readonly Classify IPv4 = Export<Classify>("rd_network_ipv4");
    private static readonly CheckLink OnLink = Export<CheckLink>("rd_network_on_link");
    private static readonly Addresses Match = Export<Addresses>("rd_network_wan_match");
    private static readonly Discovery Location = Export<Discovery>("rd_network_location");
    private static readonly Datagram Request = Export<Datagram>("rd_network_udp_request");
    private static readonly Response ResponseSeconds = Export<Response>("rd_network_udp_reply");

    private static uint Address(IPAddress? ip) => ip?.AddressFamily == AddressFamily.InterNetwork
        ? BinaryPrimitives.ReadUInt32BigEndian(ip.GetAddressBytes()) : 0;
    internal static bool IsPrivate(IPAddress ip) => IPv4(Address(ip)) == 1;
    internal static bool IsPublic(IPAddress ip) => IPv4(Address(ip)) == 2;
    internal static bool IsLanAddress(IPAddress peer)
    {
        var bytes = peer.GetAddressBytes();
        return OnLink(bytes, bytes.Length) == 1;
    }
    internal static bool WanMatch(IPAddress external, IPAddress remote, IPAddress? observed) =>
        Match(Address(external), Address(remote), Address(observed)) == 1;
    internal static bool ValidId(string id, int expected) => CheckId(id, id.Length, expected) == 1;
    internal static int UpnpFault(string action, string? code) =>
        code == null ? 0 : FaultCode(action, action.Length, code, code.Length);

    internal static string? DiscoveryLocation(byte[] packet)
    {
        int count = Location(packet, packet.Length, out int start);
        return count == 0 ? null : Encoding.ASCII.GetString(packet, start, count);
    }

    internal static byte[] MapRequest(IPAddress local, int port, int seconds, int mapped, IPAddress? suggested = null, byte[]? nonce = null)
    {
        byte[] packet = new byte[nonce == null ? 12 : 60];
        if (Request(packet, packet.Length, Address(local), checked((ushort)port), seconds, Address(suggested?.MapToIPv4()),
            checked((ushort)mapped), nonce, nonce?.Length ?? 0) != 1) throw new InvalidDataException("Invalid gateway request.");
        return packet;
    }

    internal static int ReplySeconds(byte[] request, byte[]? reply) =>
        ResponseSeconds(request, request.Length, reply, reply?.Length ?? -1);
}
#endif
