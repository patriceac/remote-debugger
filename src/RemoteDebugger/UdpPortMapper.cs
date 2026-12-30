using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using static System.Buffers.Binary.BinaryPrimitives;

namespace RemoteDebugger;

internal static class UdpPortMapper
{
    internal static Task<PortLease?> TryMapAsync(IPAddress local, IPAddress gateway, int port, int lifetimeSeconds, CancellationToken ct) =>
        TryMapAsync(local, new IPEndPoint(gateway, 5351), port, lifetimeSeconds, ct);

    internal static async Task<PortLease?> TryMapAsync(IPAddress local, IPEndPoint gateway, int port, int lifetimeSeconds, CancellationToken ct)
    {
        if (port is < 1 or > 65535 || lifetimeSeconds <= 0 || local.AddressFamily != AddressFamily.InterNetwork ||
            gateway.AddressFamily != AddressFamily.InterNetwork) return null;

        // RFC 6887 MAP. Keep the same 96-bit nonce through renewal and deletion.
        byte[] nonce = RandomNumberGenerator.GetBytes(12);
        return await PcpAsync(IPAddress.Any, 0, ct);

        async Task<PortLease?> PcpAsync(IPAddress suggestedAddress, int suggestedPort, CancellationToken token)
        {
            byte[] request;
#if RD_NATIVE_DESKTOP
            if (NativeStandby.Installed)
                request = NativeNetwork.MapRequest(local, port, lifetimeSeconds, suggestedPort, suggestedAddress, nonce);
            else
#endif
            {
                request = new byte[60];
                request[0] = 2;
                request[1] = 1;
                WriteInt32BigEndian(request.AsSpan(4), lifetimeSeconds);
                local.MapToIPv6().GetAddressBytes().CopyTo(request, 8);
                nonce.CopyTo(request, 24);
                request[36] = (byte)ProtocolType.Tcp;
                WriteUInt16BigEndian(request.AsSpan(40), (ushort)port);
                WriteUInt16BigEndian(request.AsSpan(42), (ushort)suggestedPort);
                suggestedAddress.MapToIPv6().GetAddressBytes().CopyTo(request, 44);
            }

            var reply = await ExchangeAsync(request, token);
            int seconds;
#if RD_NATIVE_DESKTOP
            if (NativeStandby.Installed)
            {
                seconds = NativeNetwork.ReplySeconds(request, reply);
                if (seconds == -1) return await NatPmpAsync(port, token);
                if (reply == null || seconds <= 0) return null;
            }
            else
#endif
            {
                // Some older NAT-PMP gateways silently drop PCP instead of reporting Unsupported Version.
                if (suggestedPort == 0 && (reply == null || reply is [0, 0x81, 0, 1, ..]))
                    return await NatPmpAsync(port, token);
                if (reply is not [2, 0x81, _, 0, ..] || reply.Length is < 60 or > 1100 || reply.Length % 4 != 0 ||
                    !reply.AsSpan(24, 12).SequenceEqual(nonce) || reply[36] != (byte)ProtocolType.Tcp ||
                    ReadUInt16BigEndian(reply.AsSpan(40)) != port) return null;
                seconds = ReadInt32BigEndian(reply.AsSpan(4));
            }

            var address = new IPAddress(reply.AsSpan(44, 16));
            int mapped = ReadUInt16BigEndian(reply.AsSpan(42));
            if (!address.IsIPv4MappedToIPv6 || mapped == 0 || seconds <= 0) return null;
            request.AsSpan(4, 4).Clear();
            request.AsSpan(42).Clear();
            return new(address.MapToIPv4(), mapped, seconds, t => PcpAsync(address, mapped, t), t => ExchangeAsync(request, t));
        }

        async Task<PortLease?> NatPmpAsync(int suggestedPort, CancellationToken token)
        {
            // RFC 6886 returns the WAN IPv4 address and TCP mapping in separate replies.
            byte[] inquiry = [0, 0];
            var address = await ExchangeAsync(inquiry, token);
            if (address == null) return null;
            byte[] request;
#if RD_NATIVE_DESKTOP
            if (NativeStandby.Installed)
            {
                if (NativeNetwork.ReplySeconds(inquiry, address) != 1) return null;
                request = NativeNetwork.MapRequest(local, port, lifetimeSeconds, suggestedPort);
            }
            else
#endif
            {
                if (address is not [0, 0x80, 0, 0, ..] || address.Length != 12) return null;
                request = new byte[12];
                request[1] = 2;
                WriteUInt16BigEndian(request.AsSpan(4), (ushort)port);
                WriteUInt16BigEndian(request.AsSpan(6), (ushort)suggestedPort);
                WriteInt32BigEndian(request.AsSpan(8), lifetimeSeconds);
            }
            var reply = await ExchangeAsync(request, token);
            if (reply == null) return null;
            int seconds;
#if RD_NATIVE_DESKTOP
            if (NativeStandby.Installed)
            {
                seconds = NativeNetwork.ReplySeconds(request, reply);
                if (seconds <= 0) return null;
            }
            else
#endif
            {
                if (reply is not [0, 0x82, 0, 0, ..] || reply.Length != 16 || ReadUInt16BigEndian(reply.AsSpan(8)) != port) return null;
                seconds = ReadInt32BigEndian(reply.AsSpan(12));
            }
            int mapped = ReadUInt16BigEndian(reply.AsSpan(10));
            if (mapped == 0 || seconds <= 0) return null;
            request.AsSpan(6).Clear();
            return new(new IPAddress(address.AsSpan(8)), mapped, seconds, t => NatPmpAsync(mapped, t), t => ExchangeAsync(request, t));
        }

        async Task<byte[]?> ExchangeAsync(byte[] request, CancellationToken token)
        {
            token.ThrowIfCancellationRequested();
            try
            {
                using var udp = new UdpClient(new IPEndPoint(local, 0));
                udp.Connect(gateway); // Accept replies only from this gateway and port.
                for (int wait = 250; wait <= 500; wait *= 2)
                {
                    using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
                    timeout.CancelAfter(wait);
                    try
                    {
                        await udp.SendAsync(request, timeout.Token);
                        return (await udp.ReceiveAsync(timeout.Token)).Buffer;
                    }
                    catch (OperationCanceledException) when (!token.IsCancellationRequested) { }
                }
            }
            catch (SocketException) { }
            return null;
        }
    }
}
