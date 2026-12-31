#if RD_NATIVE_DESKTOP
using System.Collections.Concurrent;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text.Json;

[assembly: InternalsVisibleTo("RemoteDebugger")]

namespace RemoteDebugger.Core;

// The host provides the same verified module it uses for networking. Do not
// search PATH or resolve a separate DLL from the profile being opened.
internal static class NativeSecurity
{
    private static Func<nint>? module;
    internal static void Register(Func<nint> provider)
    {
        if (Interlocked.CompareExchange(ref module, provider, null) != null)
            throw new InvalidOperationException("The security module is already registered.");
    }

    internal static T Export<T>(string name) where T : Delegate =>
        Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(
            (module ?? throw new InvalidOperationException("Missing security module."))(), name));

    internal delegate int Emit(nint data, nuint length);
    private delegate int Query(int op, byte[] request, nuint length, Emit emit);
    private static readonly ConcurrentDictionary<string, Query> Queries = new();

    internal static byte[] Receive(Func<Emit, int> run)
    {
        byte[]? result = null;
        int Copy(nint data, nuint length)
        {
            try
            {
                if (result != null || length > int.MaxValue || (length != 0 && data == 0)) return 0;
                result = new byte[(int)length];
                if (length != 0) Marshal.Copy(data, result, 0, (int)length);
                return 1;
            }
            catch { return 0; }
        }
        int status = run(Copy);
        if (status == 1 && result != null) return result;
        if (result != null) CryptographicOperations.ZeroMemory(result);
        throw status switch
        {
            -1 => new UnauthorizedAccessException("Authorization denied."),
            -2 => new InvalidDataException("Invalid protected setup file."),
            -3 => new ArgumentException("Invalid security parameters."),
            _ => new CryptographicException("Invalid or unavailable protected data.")
        };
    }

    internal static byte[] Invoke(string name, int op, object request)
    {
        var query = Queries.GetOrAdd(name, Export<Query>);
        byte[] data = JsonSerializer.SerializeToUtf8Bytes(request, Json.Options);
        try { return Receive(emit => query(op, data, (nuint)data.Length, emit)); }
        finally { CryptographicOperations.ZeroMemory(data); }
    }
}
#endif
