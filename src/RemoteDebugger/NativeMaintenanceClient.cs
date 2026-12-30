#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class CatalogCandidate(CatalogEntry entry, string file, SafeHandle owner) : IDisposable
{
    internal CatalogEntry Entry => entry;
    internal string FileName => file;
    internal SafeHandle Review => owner;
    public void Dispose() => owner.Dispose();
}

internal static class NativeMaintenanceClient
{
    private delegate int Cancelled();
    private delegate void Report(int percent);
    private delegate nint Request(byte[] request, nuint length, SafeHandle review, Cancelled cancelled,
        Report? progress, out nint data, out int size);
    private delegate void Release(nint reply);
    private static readonly Request Run = NativeFrames.Export<Request>("rd_maintenance_request");
    private static readonly Release End = NativeFrames.Export<Release>("rd_maintenance_release");

    private static readonly Reply NoReview = new();

    // Rust owns the response bytes and, for WinGet, the temporary directory.
    // Keep that directory alive until the user finishes reviewing or uploading.
    internal sealed class Reply : SafeHandle
    {
        internal Reply() : base(0, true) { }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }

        internal unsafe Response Read(object request, CancellationToken ct, SafeHandle? review = null, IProgress<int>? progress = null)
        {
            byte[] bytes = JsonSerializer.SerializeToUtf8Bytes(request, Json.Options);
            Exception? failure = null;
            void Notify(int percent)
            {
                try { progress?.Report(percent); }
                catch (Exception ex) { failure = ex; } // Never unwind through the native callback.
            }
            SetHandle(Run(bytes, (nuint)bytes.Length, review ?? NoReview,
                () => ct.IsCancellationRequested || failure != null ? 1 : 0, progress == null ? null : Notify,
                out var data, out int length));
            if (failure != null) throw failure;
            ct.ThrowIfCancellationRequested();
            if (IsInvalid || data == 0 || length <= 0) throw new InvalidDataException("Invalid maintenance request.");
            var response = JsonSerializer.Deserialize<Response>(new ReadOnlySpan<byte>((void*)data, length), Json.Options)
                ?? throw new InvalidDataException("Empty maintenance response.");
            GC.KeepAlive(this);
            if (response.Cancelled) throw new OperationCanceledException(response.Error, ct);
            if (response.Error != null) throw new InvalidDataException(response.Error);
            return response;
        }
    }

    internal sealed record Response(WingetResult[]? Results, CatalogEntry? Entry, string? FileName,
        CatalogEntry[]? Entries, JsonElement? Result, string? Error, bool Cancelled);

    internal static Task<Response> RequestAsync(object request, CancellationToken ct,
        SafeHandle? review = null, IProgress<int>? progress = null) => Task.Run(() =>
    {
        using var reply = new Reply();
        return reply.Read(request, ct, review, progress);
    }, ct);
}

internal static class CatalogSources
{
    internal static async Task<WingetResult[]> SearchAsync(string query, CancellationToken ct) =>
        (await NativeMaintenanceClient.RequestAsync(new { action = "search", query }, ct)).Results ?? throw new InvalidDataException();

    internal static Task<CatalogCandidate> InspectAsync(string file, CancellationToken ct) =>
        ReviewAsync(new { action = "inspect", file }, ct);

    internal static Task<CatalogCandidate> DownloadAsync(WingetResult result, CancellationToken ct) =>
        ReviewAsync(new { action = "download", result.Id, result.Version }, ct);

    private static Task<CatalogCandidate> ReviewAsync(object request, CancellationToken ct) => Task.Run(() =>
    {
        var reply = new NativeMaintenanceClient.Reply();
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
