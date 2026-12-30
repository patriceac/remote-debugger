#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class CatalogCandidate(CatalogEntry entry, string file, SafeHandle owner) : IDisposable
{
    internal CatalogEntry Entry => entry;
    internal string FileName => file;
    public void Dispose() => owner.Dispose();
}

internal static class CatalogSources
{
    private delegate int Cancelled();
    private delegate nint Source(byte[] request, nuint length, Cancelled cancelled, out nint data, out int size);
    private delegate void Release(nint reply);
    private static readonly Source Run = NativeFrames.Export<Source>("rd_catalog_source");
    private static readonly Release End = NativeFrames.Export<Release>("rd_catalog_release");

    // Rust owns the response bytes and, for WinGet, the temporary directory.
    // Keep that directory alive until the user finishes reviewing or uploading.
    private sealed class Reply : SafeHandle
    {
        internal Reply() : base(0, true) { }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }

        internal unsafe Response Read(object request, CancellationToken ct)
        {
            byte[] bytes = JsonSerializer.SerializeToUtf8Bytes(request, Json.Options);
            SetHandle(Run(bytes, (nuint)bytes.Length, () => ct.IsCancellationRequested ? 1 : 0, out var data, out int length));
            ct.ThrowIfCancellationRequested();
            if (IsInvalid || data == 0 || length <= 0) throw new InvalidDataException("Invalid catalog request.");
            var response = JsonSerializer.Deserialize<Response>(new ReadOnlySpan<byte>((void*)data, length), Json.Options)
                ?? throw new InvalidDataException("Empty catalog response.");
            GC.KeepAlive(this);
            if (response.Cancelled) throw new OperationCanceledException(response.Error, ct);
            if (response.Error != null) throw new InvalidDataException(response.Error);
            return response;
        }
    }

    private sealed record Response(WingetResult[]? Results, CatalogEntry? Entry, string? FileName, string? Error, bool Cancelled);

    internal static Task<WingetResult[]> SearchAsync(string query, CancellationToken ct) => Task.Run(() =>
    {
        using var reply = new Reply();
        return reply.Read(new { action = "search", query }, ct).Results ?? throw new InvalidDataException();
    }, ct);

    internal static Task<CatalogCandidate> InspectAsync(string file, CancellationToken ct) =>
        ReviewAsync(new { action = "inspect", file }, ct);

    internal static Task<CatalogCandidate> DownloadAsync(WingetResult result, CancellationToken ct) =>
        ReviewAsync(new { action = "download", result.Id, result.Version }, ct);

    private static Task<CatalogCandidate> ReviewAsync(object request, CancellationToken ct) => Task.Run(() =>
    {
        var reply = new Reply();
        try
        {
            var response = reply.Read(request, ct);
            if (response.Entry == null || string.IsNullOrEmpty(response.FileName)) throw new InvalidDataException();
            return new CatalogCandidate(response.Entry, response.FileName, reply);
        }
        catch { reply.Dispose(); throw; }
    }, ct);
}
#endif
