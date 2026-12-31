#if RD_NATIVE_DESKTOP
using System.Buffers.Binary;
using System.Net;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;

namespace RemoteDebugger;

internal static class NativeFirewall
{
    private delegate int Emit(nint data, nuint length);
    private delegate int Private(int action, byte[] program, nuint size, Emit emit);
    private delegate int Port(byte[] args, nuint size, int standby);
    private delegate int Wan(byte[] program, nuint size, uint local, uint controller, int port);

    // Copy the plan synchronously while the installer still has its verified
    // image loaded. The async child-process wait does not retain a DLL pointer.
    internal static string PrivatePlan(string path, bool ensure = false, bool remove = false)
    {
        byte[] program = Encoding.UTF8.GetBytes(path);
        string? script = null;
        int Copy(nint data, nuint length)
        {
            try { script = Marshal.PtrToStringUTF8(data, checked((int)length)); return 1; }
            catch { return 0; }
        }
        int result = SupportInstaller.UpdateGuard.WithInstallModule<Private, int>("rd_firewall_private",
            plan => plan(remove ? 2 : ensure ? 1 : 0, program, (nuint)program.Length, Copy));
        return result == 1 && script != null ? script : throw new InvalidDataException("Invalid firewall configuration.");
    }

    internal static int LeasePort(JsonElement args, bool standby)
    {
        byte[] data = JsonSerializer.SerializeToUtf8Bytes(args);
        int port = NativeFrames.Export<Port>("rd_firewall_port")(data, (nuint)data.Length, standby ? 1 : 0);
        return port != 0 ? port : throw new ArgumentException("Unexpected WAN lease parameter or unavailable callback.");
    }

    internal static void Add(string path, IPAddress local, IPAddress controller, int port)
    {
        byte[] program = Encoding.UTF8.GetBytes(path);
        if (NativeFrames.Export<Wan>("rd_firewall_wan")(program, (nuint)program.Length,
            BinaryPrimitives.ReadUInt32BigEndian(local.GetAddressBytes()),
            BinaryPrimitives.ReadUInt32BigEndian(controller.GetAddressBytes()), port) != 1)
            throw new UnauthorizedAccessException("Automatic WAN requires an active Private network with inbound filtering.");
    }

    internal static void Remove()
    {
        if (SupportInstaller.UpdateGuard.WithInstallModule<Wan, int>("rd_firewall_wan",
            apply => apply([], 0, 0, 0, 0)) != 1)
            throw new IOException("Unable to remove the temporary WAN firewall rule.");
    }
}
#endif
