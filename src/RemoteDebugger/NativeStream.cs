#if RD_NATIVE_DESKTOP
global using StreamAcknowledgements = RemoteDebugger.NativeAcknowledgements;
global using ReceiverWire = RemoteDebugger.NativeStream;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeStream
{
    internal const int HeaderBytes = 25;
    [StructLayout(LayoutKind.Sequential)]
    private struct Metadata { internal long Sequence, Timestamp; internal double EncodeMs; internal int Kind; }
    private delegate int DataLength(byte[] prefix);
    private delegate int Decode(byte[] header, out Metadata result);
    private delegate int Encode(in Metadata header, byte[] payload, int count, [Out] byte[] frame, int capacity);
    internal delegate double LegacyFn(int fps, int unchanged, double elapsedMs);
    private static readonly DataLength Size = NativeFrames.Export<DataLength>("rd_stream_length");
    private static readonly Decode Read = NativeFrames.Export<Decode>("rd_stream_header");
    private static readonly Encode Write = NativeFrames.Export<Encode>("rd_stream_write");
    internal static readonly LegacyFn LegacyDelay = NativeFrames.Export<LegacyFn>("rd_stream_legacy_wait");

    internal static async Task WriteStreamPacketAsync(Stream stream, StreamPacket packet, CancellationToken ct)
    {
        int length = packet.Payload.Length;
        if (length > Wire.MaxFrame - HeaderBytes) throw new InvalidDataException("Stream packet exceeds 4 MiB.");
        var header = new Metadata { Kind = (int)packet.Kind, Sequence = packet.Sequence,
            Timestamp = packet.CapturedUtc.ToUnixTimeMilliseconds(), EncodeMs = packet.CaptureEncodeMs };
        byte[] frame = new byte[4 + HeaderBytes + length];
        if (Write(header, packet.Payload, length, frame, frame.Length) != 1)
            throw new InvalidDataException("Invalid stream packet.");
        await stream.WriteAsync(frame, ct);
        await stream.FlushAsync(ct);
    }

    internal static async Task<StreamPacket> ReadStreamPacketAsync(Stream stream, CancellationToken ct)
    {
        byte[] prefix = new byte[4];
        await stream.ReadExactlyAsync(prefix, ct);
        int count = Size(prefix);
        if (count is < 0 or > Wire.MaxFrame - HeaderBytes) throw new InvalidDataException("Invalid stream packet length.");
        byte[] header = new byte[HeaderBytes];
        await stream.ReadExactlyAsync(header, ct);
        if (Read(header, out var metadata) != 1) throw new InvalidDataException("Unknown stream packet kind.");
        byte[] payload = new byte[count];
        await stream.ReadExactlyAsync(payload, ct);
        return new StreamPacket((StreamPacketKind)metadata.Kind, metadata.Sequence,
            DateTimeOffset.FromUnixTimeMilliseconds(metadata.Timestamp), metadata.EncodeMs, payload);
    }

    [Flags] internal enum Codec
    {
        LiveDesktop = 1, Pause = 2, Interactive = 4, Preview = 8, MobileRegions = 16,
        DesktopRegions = 32, Deferred = 64, StartEncoder = 128
    }
    private delegate Codec CodecFn(int flags, int fps, int interactiveFps, int width);
    private static readonly CodecFn Negotiate = NativeFrames.Export<CodecFn>("rd_stream_codec");

    internal static Codec Select(Request request, bool video, bool idle, bool mobile, bool signedOut, int fps, int maxWidth)
    {
        bool Option(string key) => request.Args.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.True;
        int flags = (video ? 1 : 0) | (idle ? 2 : 0) | (mobile ? 4 : 0) | (signedOut ? 8 : 0) |
            (request.DesktopGeneration > 0 && Option("followDesktop") ? 16 : 0) |
            (Option("jpegRegions") ? 32 : 0) | (Option("desktopPause") ? 64 : 0);
        return Negotiate(flags, fps, request.Args.Int("interactiveFps"), maxWidth);
    }

    internal delegate int PreviewFn(int width, int height, int requested);
    internal delegate Forward ForwardFn(long sequence, long generation, int control, int bytes, ref long next);
    internal static readonly PreviewFn Preview = NativeFrames.Export<PreviewFn>("rd_stream_preview");
    internal static readonly ForwardFn Packet = NativeFrames.Export<ForwardFn>("rd_stream_forward");
    [Flags] internal enum Forward { Invalid = 0, Send = 1, Sample = 2, Grant = 4, Renumber = 8 }
}

// Each stream lends one locked source to Rust and copies the resulting wire
// packet before any asynchronous writes or codec change notifications.
internal sealed class NativeSender : IDisposable
{
    [StructLayout(LayoutKind.Sequential)]
    private struct Picture
    {
        internal long Sequence, Timestamp;
        internal double CaptureMs;
        internal nint Pixels, Layout;
        internal int LayoutLength, Width, Height, Stride, MaxWidth, Quality, Fps, Flags;
    }

    internal enum Fallback { None, Failed, Slow }
    private delegate nint Create();
    private delegate void Reset(CodecHandle sender);
    private delegate int Submit(CodecHandle sender, nint codec, in Picture picture, out nint packet, out Fallback fallback);
    private static readonly Create Open = NativeFrames.Export<Create>("rd_sender_create");
    private static readonly Reset Clear = NativeFrames.Export<Reset>("rd_sender_reset");
    private static readonly Submit Write = NativeFrames.Export<Submit>("rd_sender_encode");
    private static readonly CodecHandle.Release Close = NativeFrames.Export<CodecHandle.Release>("rd_sender_close");
    private readonly CodecHandle sender = new(Open(), Close);

    internal void ResetRegions() => Clear(sender);
    public void Dispose() => sender.Dispose();

    internal unsafe byte[]? Encode(CapturedDesktop capture, H264Encoder? encoder, long sequence, int fps,
        int maxWidth, int quality, bool regions, bool interactive, out Fallback fallback)
    {
        var image = capture.Bitmap;
        var format = DesktopCapture.ReadFormat(image);
        var data = image.LockBits(new Rectangle(Point.Empty, image.Size), ImageLockMode.ReadOnly, format);
        try
        {
            string layout = capture.Geometry.LayoutId;
            fixed (char* id = layout)
            {
                var picture = new Picture
                {
                    Sequence = sequence, Timestamp = capture.CapturedUtc.ToUnixTimeMilliseconds(), CaptureMs = capture.TotalCaptureMs,
                    Pixels = data.Scan0, Layout = (nint)id, LayoutLength = layout.Length, Width = data.Width, Height = data.Height,
                    Stride = data.Stride, MaxWidth = maxWidth, Quality = quality, Fps = fps,
                    Flags = (regions ? 1 : 0) | (capture.CaptureMethod is "WGC" or "DXGI" ? 4 : 0) |
                        (interactive ? 8 : 0) | (format == PixelFormat.Format32bppArgb ? 16 : 0)
                };
                int length;
                nint packet;
                if (encoder == null) length = Write(sender, 0, picture, out packet, out fallback);
                else lock (encoder.Handle)
                {
                    ObjectDisposedException.ThrowIf(encoder.Handle.IsClosed, encoder);
                    length = Write(sender, encoder.Handle.DangerousGetHandle(), picture, out packet, out fallback);
                }
                if (length == 0) return null;
                if (length == -2) throw new IOException("Encoded image exceeds 2 MiB; lower maxWidth or quality.");
                if (length <= 4 + NativeStream.HeaderBytes || length > Wire.MaxFrame + 4 || packet == 0)
                    throw new InvalidDataException("Failed to encode the desktop frame.");
                byte[] frame = GC.AllocateUninitializedArray<byte>(length);
                Marshal.Copy(packet, frame, 0, length);
                GC.KeepAlive(sender);
                return frame;
            }
        }
        finally { image.UnlockBits(data); }
    }
}

// Rust tracks the ordered window and validates generation-bound acknowledgements.
// The stream stays in the existing authenticated transport, including cancellation.
internal sealed class NativeAcknowledgements(Stream stream, CancellationToken ct, Action activity,
    bool interactive = false, long captureGeneration = 0) : IAsyncDisposable
{
    internal const long NoSample = -2;
    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct Window
    {
        private fixed long frames[4];
        internal int Count;
    }

    private delegate int Advance(ref Window window, int limit, long sequence, long generation, long received);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_stream_ack");
    private readonly CancellationTokenSource lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
    private Window window;
    private Task<JsonElement>? pending;

    internal async Task AddAsync(long sequence)
    {
        int action = Step(ref window, interactive ? 4 : 2, sequence, 0, 0);
        if (action < 0) throw new InvalidDataException("Stream acknowledgement window overflow.");
        pending ??= ReadAsync();
        if (action != 0) await CompleteAsync();
    }

    internal Task ObserveAsync() => pending?.IsCompleted == true ? CompleteAsync() : Task.CompletedTask;
    internal async Task DrainAsync()
    {
        while (pending != null) await CompleteAsync();
    }

    private async Task CompleteAsync()
    {
        var ack = await pending!;
        long sequence = ack.Long("sequence", long.MinValue);
        long received = captureGeneration > 0 && sequence != -1 ? ack.Long("capture") : 0;
        int action = Step(ref window, 0, sequence, captureGeneration, received);
        if (action < 0) throw new InvalidDataException("Invalid stream acknowledgement.");
        if (action != 0) activity();
        pending = window.Count == 0 ? null : ReadAsync();
    }

    private async Task<JsonElement> ReadAsync()
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
        timeout.CancelAfter(TimeSpan.FromSeconds(5));
        return await NativeRpc.ReadAsync<JsonElement>(stream, timeout.Token);
    }

    public async ValueTask DisposeAsync()
    {
        lifetime.Cancel();
        if (pending != null) { try { await pending; } catch { } }
        lifetime.Dispose();
    }
}
#else
global using ReceiverWire = RemoteDebugger.Core.Wire;
#endif
