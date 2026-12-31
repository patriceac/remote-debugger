#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace RemoteDebugger.Core;

// Rust owns the live participant, key confirmation, proof and grant binding.
// The same DTOs and async transports serve both Windows build configurations.
public sealed partial class PairingExchange
{
    private delegate nint Create(int agent, byte[] input, int length);
    private delegate int Advance(ExchangeHandle handle, int op, byte[]? input, int length, [Out] byte[]? output, int capacity);
    private delegate void Release(nint handle);
    private static readonly Create Start = NativeSecurity.Export<Create>("rd_pair_open");
    private static readonly Advance Step = NativeSecurity.Export<Advance>("rd_pair_step");
    private static readonly Release End = NativeSecurity.Export<Release>("rd_pair_close");

    private sealed class ExchangeHandle : SafeHandle
    {
        internal ExchangeHandle(nint value) : base(0, true) => SetHandle(value);
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }
    }

    private readonly ExchangeHandle handle;
    private readonly string role;

    public PairingExchange(string role, string code, string fingerprint, string binaryHash)
    {
        if (role is not ("agent" or "controller")) throw new ArgumentException("Invalid pairing role.");
        if (!ValidSecret(code)) throw new ArgumentException("Invalid pairing secret.");
        if (!ValidHash(fingerprint) || !ValidHash(binaryHash)) throw new ArgumentException("Invalid pairing identity.");
        this.role = role;
        byte[] input = new byte[128 + code.Length];
        try
        {
            Encoding.ASCII.GetBytes(fingerprint, input.AsSpan());
            Encoding.ASCII.GetBytes(binaryHash, input.AsSpan(64));
            Encoding.ASCII.GetBytes(code, input.AsSpan(128));
            handle = new ExchangeHandle(Start(role == "agent" ? 1 : 0, input, input.Length));
            if (handle.IsInvalid) throw new AuthenticationException("Pairing initialization failed.");
        }
        finally { CryptographicOperations.ZeroMemory(input); }
    }

    private PakeMessage Send(int round)
    {
        byte[] data = new byte[8192];
        int n = Step(handle, round, null, 0, data, data.Length);
        if (n <= 0) throw new InvalidOperationException("Invalid pairing round.");
        return JsonSerializer.Deserialize<PakeMessage>(data.AsSpan(0, n), Json.Options)
            ?? throw new InvalidDataException("Invalid pairing frame.");
    }

    private void Receive(int round, PakeMessage message)
    {
        byte[] data = JsonSerializer.SerializeToUtf8Bytes(message, Json.Options);
        int result = Step(handle, -round, data, data.Length, null, 0);
        if (result == -1) throw new InvalidDataException("Invalid pairing frame.");
        if (result != 0) throw new AuthenticationException("Pairing confirmation failed.");
    }

    public PakeMessage Round1() => Send(1);
    public PakeMessage Round2() => Send(2);
    public PakeMessage Round3() => Send(3);
    public void ReceiveRound1(PakeMessage message) => Receive(1, message);
    public void ReceiveRound2(PakeMessage message) => Receive(2, message);
    public void ReceiveRound3(PakeMessage message) => Receive(3, message);

    public string Proof(string sender, string token = "")
    {
        if (sender != role) throw new InvalidOperationException("Incorrect pairing role.");
        byte[] input = Encoding.UTF8.GetBytes(token), output = new byte[64];
        try
        {
            if (Step(handle, 4, input, input.Length, output, output.Length) != output.Length)
                throw new InvalidOperationException("Pairing was not mutually confirmed.");
            return Encoding.ASCII.GetString(output);
        }
        finally { CryptographicOperations.ZeroMemory(input); }
    }

    public bool VerifyProof(string proof, string sender, string token = "")
    {
        if (!ValidHash(proof) || sender != (role == "agent" ? "controller" : "agent")) return false;
        byte[] input = new byte[64 + Encoding.UTF8.GetByteCount(token)];
        try
        {
            Encoding.ASCII.GetBytes(proof, input.AsSpan());
            Encoding.UTF8.GetBytes(token, input.AsSpan(64));
            return Step(handle, -4, input, input.Length, null, 0) == 1;
        }
        finally { CryptographicOperations.ZeroMemory(input); }
    }

    public void Dispose() => handle.Dispose();
}

public sealed class PairingGate(TimeProvider? clock = null)
{
    public static readonly TimeSpan Lifetime = TimeSpan.FromMinutes(5);
    private enum Op { Current, Open, Private, Close, Begin, Complete, Consume }
    private delegate nint Create();
    private delegate int Advance(GateHandle handle, Op op, long now, byte[]? input, int length, [Out] byte[] output, out long expiry);
    private delegate void Release(nint handle);
    private static readonly Create Start = NativeSecurity.Export<Create>("rd_pair_gate_open");
    private static readonly Advance Step = NativeSecurity.Export<Advance>("rd_pair_gate_step");
    private static readonly Release End = NativeSecurity.Export<Release>("rd_pair_gate_close");

    private sealed class GateHandle : SafeHandle
    {
        internal GateHandle() : base(0, true) => SetHandle(Start());
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }
    }

    private readonly GateHandle handle = new();
    private readonly TimeProvider time = clock ?? TimeProvider.System;

    private (string? Code, long Expires, bool Ok) Apply(Op op, string? value = null)
    {
        byte[]? input = value == null ? null : Encoding.UTF8.GetBytes(value);
        byte[] output = new byte[64];
        try
        {
            int n = Step(handle, op, time.GetUtcNow().UtcTicks, input, input?.Length ?? 0, output, out long expires);
            if (n < 0) throw new InvalidOperationException("Pairing gate unavailable.");
            return (n > 1 ? Encoding.ASCII.GetString(output, 0, n) : null, expires, n == 1);
        }
        finally
        {
            if (input != null) CryptographicOperations.ZeroMemory(input);
            CryptographicOperations.ZeroMemory(output);
        }
    }

    public string? CurrentCode => Apply(Op.Current).Code;
    public DateTimeOffset ExpiresUtc => new(Apply(Op.Current).Expires, TimeSpan.Zero);
    public string Open() => Apply(Op.Open).Code ?? throw new InvalidOperationException("Pairing gate unavailable.");
    public void OpenPrivate() => Apply(Op.Private);
    public void OpenPrivate(string secret)
    {
        if (!PairingExchange.ValidHash(secret) || !Apply(Op.Private, secret).Ok)
            throw new ArgumentException("Invalid private authentication secret.");
    }

    public void Close() => Apply(Op.Close);
    public string? BeginAttempt() => Apply(Op.Begin).Code;
    public bool CompleteAttempt(string reservedCode) => Apply(Op.Complete, reservedCode).Ok;
    public bool TryConsume(string candidate) => Apply(Op.Consume, candidate).Ok;
}
#endif
