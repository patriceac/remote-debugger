#if RD_NATIVE_DESKTOP
using System.Net;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativePrivateAccess
{
    internal enum Action { Deny, Cached, Profile, CheckPeer, CheckSelf, Allow, ForgetPeer, RemoveSelf, Unavailable }
    internal enum Event { Begin, Profile, Peer, Self }
    [Flags] internal enum Facts { Match = 1, Protected = 2, Removed = 4, Identified = 8 }
    [StructLayout(LayoutKind.Sequential)]
    internal struct Lease
    {
        private long until;
        private int revoked;
        internal Action Next(Event step, Facts facts = 0, HttpStatusCode status = 0) =>
            Advance(ref this, step, Environment.TickCount64, facts, status);
    }

    private delegate Action Authorize(ref Lease state, Event step, long now, Facts facts, HttpStatusCode status);
    private delegate int CheckIdentity([MarshalAs(UnmanagedType.LPWStr)] string? value, int length, int isProtected);
    private delegate int Emit(nint data, nuint length);
    private delegate int Query(byte[] input, nuint length, Emit emit);
    private static readonly Authorize Advance = NativeFrames.Export<Authorize>("rd_controller_authorize");
    private static readonly CheckIdentity Validate = NativeFrames.Export<CheckIdentity>("rd_private_identity");
    private static readonly Query Read = NativeFrames.Export<Query>("rd_private_query");

    internal static bool Identity(string? fingerprint, bool isProtected = true) =>
        Validate(fingerprint, fingerprint?.Length ?? 0, isProtected ? 1 : 0) == 1;

    internal static byte[]? Bytes(object command)
    {
        var input = JsonSerializer.SerializeToUtf8Bytes(command, Json.Options);
        byte[]? result = null;
        int Copy(nint data, nuint length)
        {
            try
            {
                result = new byte[checked((int)length)];
                Marshal.Copy(data, result, 0, result.Length);
                return 1;
            }
            catch { return 0; }
        }
        return Read(input, (nuint)input.Length, Copy) == 1 ? result : null;
    }

    internal static T? Get<T>(object command) => Bytes(command) is { } bytes
        ? JsonSerializer.Deserialize<T>(bytes, Json.Options) : default;

    internal sealed record Request(string Path, bool Controller, JsonElement Payload);
}
#endif
