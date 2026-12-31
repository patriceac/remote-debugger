using System.Security.Cryptography;
using System.Text;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
#endif

namespace RemoteDebugger;

// Only the controller's interactive restart flow can release this credential.
internal sealed class RestartCredential
{
#if RD_NATIVE_DESKTOP
    private enum Action { Exists, Provider, Forget, Password, Pin, Open }
    private delegate int Store(Action action, [MarshalAs(UnmanagedType.LPWStr)] string root, int rootLength,
        byte[] context, nuint contextLength, [MarshalAs(UnmanagedType.LPWStr)] string? value, int length, NativeSecurity.Emit? emit);
    private static readonly Store Access = NativeSecurity.Export<Store>("rd_restart_credential");
    private readonly string root;
    private readonly byte[] context;
#else
    private readonly string path;
    private readonly byte[] binding;
#endif
    internal RestartCredential(string root, string fingerprint, string accountSid)
    {
        if (!PairingExchange.ValidHash(fingerprint) || !(new System.Security.Principal.SecurityIdentifier(accountSid).IsAccountSid() || accountSid.StartsWith("S-1-12-1-", StringComparison.Ordinal)))
            throw new ArgumentException("A verified device and Windows account are required.");
        string scope = "RemoteDebugger/Restart/v1/" + fingerprint.ToUpperInvariant() + "/" + accountSid;
#if RD_NATIVE_DESKTOP
        this.root = Path.GetFullPath(root);
        context = Encoding.UTF8.GetBytes(scope);
#else
        binding = Convert.FromHexString(Safety.Hash(scope));
        path = Path.Combine(root, "restart-credentials", Convert.ToHexString(binding) + ".dpapi");
#endif
    }

#if RD_NATIVE_DESKTOP
    private int Invoke(Action action, string? value = null, NativeSecurity.Emit? emit = null) =>
        Access(action, root, root.Length, context, (nuint)context.Length, value, value?.Length ?? 0, emit);

    internal bool Exists => Invoke(Action.Exists) == 1;
    internal bool? SavedPin => Invoke(Action.Provider) switch { 1 => false, 2 => true, _ => null };
    internal void Forget()
    {
        if (Invoke(Action.Forget) != 1) throw new IOException("Unable to remove the saved sign-in value.");
    }

    internal void Save(string secret, bool pin)
    {
        int result = Invoke(pin ? Action.Pin : Action.Password, secret);
        if (result == -3) throw new ArgumentException("Invalid Windows sign-in value.");
        if (result != 1) throw new IOException("Unable to protect the sign-in value.");
    }

    internal async Task UseAsync(Func<ReadOnlyMemory<byte>, bool, Task> use, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        byte[] plain;
        try { plain = NativeSecurity.Receive(emit => Invoke(Action.Open, emit: emit)); }
        catch (CryptographicException) { return; }
        try
        {
            ct.ThrowIfCancellationRequested();
            await use(plain.AsMemory(1), plain[0] == 1);
        }
        finally { CryptographicOperations.ZeroMemory(plain); }
    }
#else
    internal bool Exists => File.Exists(path);
    internal bool? SavedPin
    {
        get
        {
            try { using var file = File.OpenRead(path); return file.ReadByte() switch { 0 => false, 1 => true, _ => null }; }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return null; }
        }
    }
    internal void Forget() => File.Delete(path);
    internal void Save(string secret, bool pin)
    {
        if (secret.Length is 0 or > 512 || secret.Any(char.IsControl)) throw new ArgumentException("Invalid Windows sign-in value.");
        byte[] plain = new byte[1 + Encoding.UTF8.GetByteCount(secret)];
        plain[0] = pin ? (byte)1 : (byte)0;
        Encoding.UTF8.GetBytes(secret, plain.AsSpan(1));
        string temp = path + "." + Guid.NewGuid().ToString("N");
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        try
        {
            using (var output = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                output.WriteByte(plain[0]);
                output.Write(ProtectedData.Protect(plain, binding, DataProtectionScope.CurrentUser));
            }
            File.Move(temp, path, true);
        }
        finally { CryptographicOperations.ZeroMemory(plain); File.Delete(temp); }
    }

    internal async Task UseAsync(Func<ReadOnlyMemory<byte>, bool, Task> use, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        byte[] record, plain;
        try
        {
            record = File.ReadAllBytes(path);
            if (record.Length < 2) return;
            plain = ProtectedData.Unprotect(record[1..], binding, DataProtectionScope.CurrentUser);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or CryptographicException) { return; }
        try
        {
            if (plain.Length < 2 || plain[0] > 1 || plain[0] != record[0]) return;
            ct.ThrowIfCancellationRequested();
            await use(plain.AsMemory(1), plain[0] == 1);
        }
        finally { CryptographicOperations.ZeroMemory(plain); }
    }
#endif
}
