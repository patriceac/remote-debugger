#if RD_NATIVE_DESKTOP
global using ProtectedData = RemoteDebugger.NativeProtectedData;
using System.Buffers.Binary;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeProtectedData
{
    private delegate int Transform(int op, byte[] input, nuint len, byte[]? entropy, nuint size, NativeSecurity.Emit emit);
    private static readonly Transform Dpapi = NativeSecurity.Export<Transform>("rd_dpapi");

    internal static byte[] Protect(byte[] input, byte[]? entropy, DataProtectionScope scope) =>
        TransformData(input, entropy, scope, true);
    internal static byte[] Unprotect(byte[] input, byte[]? entropy, DataProtectionScope scope) =>
        TransformData(input, entropy, scope, false);

    private static byte[] TransformData(byte[] input, byte[]? entropy, DataProtectionScope scope, bool encrypt)
    {
        int op = scope switch
        {
            DataProtectionScope.CurrentUser => 0,
            DataProtectionScope.LocalMachine => 2,
            _ => throw new ArgumentOutOfRangeException(nameof(scope))
        };
        return NativeSecurity.Receive(emit => Dpapi(op | (encrypt ? 1 : 0), input, (nuint)input.Length,
            entropy, (nuint)(entropy?.Length ?? 0), emit));
    }
}

internal static class NativeIdentity
{
    internal enum Grant { Deny, Allow, Rebind, WrongBuild }
    private unsafe delegate Grant CheckGrant(uint facts, byte* hash, byte* token, byte* paired, byte* binary);
    private static readonly CheckGrant Authorize = NativeSecurity.Export<CheckGrant>("rd_grant_check");

    internal static unsafe Grant Evaluate(Request request, string hash, string paired, bool enabled, bool current,
        bool sameController, bool updateOnly, bool mobile, bool service, bool bound)
    {
        if (hash.Length != 64 || paired.Length != 64 || request.Token?.Length != 64 || request.BinarySha256?.Length != 64)
            return Grant.Deny;
        uint flags = (enabled ? 1u : 0) | (current ? 2u : 0) | (sameController ? 4u : 0) |
            (updateOnly ? 8u : 0) | (mobile ? 16u : 0) | (service ? 32u : 0) | (bound ? 64u : 0);
        Span<byte> data = stackalloc byte[256];
        Encoding.ASCII.GetBytes(hash, data);
        Encoding.ASCII.GetBytes(request.Token, data[64..]);
        Encoding.ASCII.GetBytes(paired, data[128..]);
        Encoding.ASCII.GetBytes(request.BinarySha256, data[192..]);
        try { fixed (byte* p = data) return Authorize(flags, p, p + 64, p + 128, p + 192); }
        finally { CryptographicOperations.ZeroMemory(data); }
    }

    internal static X509Certificate2 Controller(string root, string trusted)
    {
        byte[] data = UpdateAdminProof.Query(5, new { root = Path.GetFullPath(root), trusted });
        try
        {
            int length = BinaryPrimitives.ReadInt32LittleEndian(data);
            using var key = ECDsa.Create();
            key.ImportPkcs8PrivateKey(data.AsSpan(4, length), out int consumed);
            if (consumed != length) throw new CryptographicException("Invalid controller key.");
            using var certificate = new X509Certificate2(data.AsSpan(4 + length));
            return certificate.CopyWithPrivateKey(key);
        }
        finally { CryptographicOperations.ZeroMemory(data); }
    }
}
#endif
