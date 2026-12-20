using System.Net;
using System.Net.Sockets;
using RemoteDebugger;
using Xunit;
using static System.Buffers.Binary.BinaryPrimitives;

public sealed class UdpPortMapperTests
{
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task PcpRequiresMatchingNonceAndReusesAssignedEndpoint(bool wrongNonce)
    {
        using var gateway = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var ct = deadline.Token;
        var mapping = UdpPortMapper.TryMapAsync(IPAddress.Loopback, (IPEndPoint)gateway.Client.LocalEndPoint!, 45832, 300, ct);
        var request = await gateway.ReceiveAsync(ct);
        Assert.Equal(60, request.Buffer.Length);
        Assert.Equal(new byte[] { 2, 1 }, request.Buffer[..2]);
        Assert.Equal(IPAddress.Loopback.MapToIPv6(), new IPAddress(request.Buffer[8..24]));
        Assert.Equal(6, request.Buffer[36]);
        Assert.Equal(45832, ReadUInt16BigEndian(request.Buffer.AsSpan(40)));
        var response = request.Buffer.ToArray();
        response[1] = 0x81;
        if (wrongNonce) response[24] ^= 1;
        WriteInt32BigEndian(response.AsSpan(4), 120);
        WriteUInt16BigEndian(response.AsSpan(42), 55001);
        IPAddress.Parse("203.0.113.1").MapToIPv6().GetAddressBytes().CopyTo(response, 44);
        await gateway.SendAsync(response, request.RemoteEndPoint, ct);
        var lease = await mapping;
        if (wrongNonce) { Assert.Null(lease); return; }
        Assert.NotNull(lease);
        Assert.Equal(IPAddress.Parse("203.0.113.1"), lease.ExternalAddress);
        Assert.Equal(55001, lease.ExternalPort);
        Assert.Equal(120, lease.LifetimeSeconds);
        var renewal = lease.RenewAsync(ct);
        var renew = await gateway.ReceiveAsync(ct);
        Assert.Equal(response[24..], renew.Buffer[24..]);
        await gateway.SendAsync(response, renew.RemoteEndPoint, ct);
        var renewed = await renewal;
        Assert.NotNull(renewed);
        var deletion = renewed.DeleteAsync(ct);
        var delete = await gateway.ReceiveAsync(ct);
        Assert.Equal(request.Buffer[24..42], delete.Buffer[24..42]);
        Assert.Equal(0, ReadInt32BigEndian(delete.Buffer.AsSpan(4)));
        Assert.Equal(new byte[18], delete.Buffer[42..]);
        delete.Buffer[1] = 0x81;
        await gateway.SendAsync(delete.Buffer, delete.RemoteEndPoint, ct);
        await deletion;
    }

    [Fact]
    public async Task NatPmpFallsBackOnVersionErrorAndDeletesOnlyItsTcpPort()
    {
        using var gateway = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var ct = deadline.Token;
        var mapping = UdpPortMapper.TryMapAsync(IPAddress.Loopback, (IPEndPoint)gateway.Client.LocalEndPoint!, 45832, 300, ct);
        var pcp = await gateway.ReceiveAsync(ct);
        await gateway.SendAsync(new byte[] { 0, 0x81, 0, 1, 0, 0, 0, 1 }, pcp.RemoteEndPoint, ct);
        var address = await gateway.ReceiveAsync(ct);
        Assert.Equal(new byte[] { 0, 0 }, address.Buffer);
        await gateway.SendAsync(new byte[] { 0, 0x80, 0, 0, 0, 0, 0, 1, 203, 0, 113, 2 }, address.RemoteEndPoint, ct);
        var request = await gateway.ReceiveAsync(ct);
        Assert.Equal(new byte[] { 0, 2, 0, 0, 0xb3, 8, 0xb3, 8, 0, 0, 1, 44 }, request.Buffer);
        byte[] response = [0, 0x82, 0, 0, 0, 0, 0, 1, 0xb3, 8, 0xd6, 0xd9, 0, 0, 0, 60];
        await gateway.SendAsync(response, request.RemoteEndPoint, ct);
        var lease = await mapping;
        Assert.NotNull(lease);
        Assert.Equal(IPAddress.Parse("203.0.113.2"), lease.ExternalAddress);
        Assert.Equal(55001, lease.ExternalPort);
        Assert.Equal(60, lease.LifetimeSeconds);
        var deletion = lease.DeleteAsync(ct);
        var delete = await gateway.ReceiveAsync(ct);
        Assert.Equal(new byte[] { 0, 2, 0, 0, 0xb3, 8, 0, 0, 0, 0, 0, 0 }, delete.Buffer);
        response.AsSpan(10).Clear();
        await gateway.SendAsync(response, delete.RemoteEndPoint, ct);
        await deletion;
    }
}
