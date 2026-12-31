#if RD_NATIVE_DESKTOP
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeMaintenanceClient
{
    private delegate int Cancelled();
    private delegate nint Request(byte[] request, nuint length, Cancelled cancelled, out nint data, out int size);
    private delegate void Release(nint reply);
    private static readonly Request Run = NativeFrames.Export<Request>("rd_maintenance_request");
    private static readonly Release End = NativeFrames.Export<Release>("rd_maintenance_release");

    internal sealed record Response(JsonElement? Result, string? Error, bool Cancelled);

    internal static unsafe Task<Response> RequestAsync(object request, CancellationToken ct) => Task.Run(() =>
    {
        byte[] bytes = JsonSerializer.SerializeToUtf8Bytes(request, Json.Options);
        var reply = Run(bytes, (nuint)bytes.Length, () => ct.IsCancellationRequested ? 1 : 0, out var data, out int length);
        if (reply == 0) throw new InvalidDataException("Invalid maintenance request.");
        try
        {
            ct.ThrowIfCancellationRequested();
            if (data == 0 || length <= 0) throw new InvalidDataException("Invalid maintenance response.");
            var response = JsonSerializer.Deserialize<Response>(new ReadOnlySpan<byte>((void*)data, length), Json.Options)
                ?? throw new InvalidDataException("Empty maintenance response.");
            if (response.Cancelled) throw new OperationCanceledException(response.Error, ct);
            if (response.Error != null) throw new InvalidDataException(response.Error);
            return response;
        }
        finally { End(reply); }
    }, ct);
}
#endif
