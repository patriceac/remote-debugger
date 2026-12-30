#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The installed module owns both codec contexts and the checked FFmpeg ABI.
// Borrowed packet/pixel memory never leaves the synchronous per-context lock.
internal static class FfmpegRuntime
{
    private delegate int Check();
    internal static bool IsAvailable()
    {
        try { return NativeFrames.Export<Check>("rd_frame_h264_available")() == 1; }
        catch { return false; }
    }
    internal static void EnsureAvailable()
    {
        if (!IsAvailable()) throw new InvalidOperationException("The bundled H.264 runtime is unavailable.");
    }
}

internal sealed class CodecHandle : SafeHandle
{
    internal delegate void Release(nint value);
    private readonly Release close;
    internal CodecHandle(nint value, Release release) : base(0, true)
    {
        close = release;
        SetHandle(value);
        if (IsInvalid) throw new InvalidOperationException("Could not open the video codec.");
    }
    public override bool IsInvalid => handle == 0;
    protected override bool ReleaseHandle() { close(handle); return true; }
}

internal sealed class H264Encoder : IDisposable
{
    private delegate nint Create(int sw, int sh, int w, int h, int fps, int quality, int preferHardware);
    private delegate nint CodecName(CodecHandle value);
    private delegate int Write(CodecHandle value, nint pixels, int pitch, long sequence, out nint packet);
    private static readonly Create Open = NativeFrames.Export<Create>("rd_frame_h264_open");
    private static readonly CodecName GetName = NativeFrames.Export<CodecName>("rd_frame_h264_name");
    private static readonly Write Submit = NativeFrames.Export<Write>("rd_frame_h264_encode");
    private static readonly CodecHandle.Release Close = NativeFrames.Export<CodecHandle.Release>("rd_frame_h264_close");
    private readonly Size size;
    private readonly CodecHandle codec;
    internal CodecHandle Handle => codec;
    internal string Name { get { lock (codec) return Marshal.PtrToStringUTF8(GetName(codec)) ?? ""; } }

    public H264Encoder(int sourceWidth, int sourceHeight, int width, int height, int fps, int quality, bool preferHardware = true)
    {
        size = new Size(sourceWidth, sourceHeight);
        codec = new(Open(sourceWidth, sourceHeight, width, height, fps, quality, preferHardware ? 1 : 0), Close);
    }

    public EncodedVideoFrame Encode(Bitmap bitmap, long sequence)
    {
        lock (codec)
        {
            ObjectDisposedException.ThrowIf(codec.IsClosed, this);
            if (bitmap.Size != size) throw new ArgumentException("The captured bitmap dimensions changed.", nameof(bitmap));
            var watch = Stopwatch.StartNew();
            var data = bitmap.LockBits(new Rectangle(Point.Empty, size), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
            try
            {
                int length = Submit(codec, data.Scan0, data.Stride, sequence, out var output);
                if (length is <= 0 or > 4194279 || output == 0) throw new InvalidDataException("Failed to encode the H.264 frame.");
                byte[] packet = new byte[length];
                Marshal.Copy(output, packet, 0, length);
                return new(packet, watch.Elapsed.TotalMilliseconds);
            }
            finally { bitmap.UnlockBits(data); }
        }
    }

    public void Dispose() { lock (codec) codec.Dispose(); }
}

// The decoder owns the reconstruction canvas across all negotiated packet kinds.
// Only the detached frame handed to the Windows presenter uses a managed bitmap.
internal sealed class VideoDecoder(bool h264, bool regions, BitmapPool? pool = null) : IDisposable
{
    private delegate nint Create(int h264, int regions);
    private delegate int Read(CodecHandle value, int kind, nint packet, int length, out nint pixels, out int width, out int height);
    private static readonly Create Open = NativeFrames.Export<Create>("rd_video_decoder_open");
    private static readonly Read DecodePacket = NativeFrames.Export<Read>("rd_video_decode");
    private static readonly CodecHandle.Release Close = NativeFrames.Export<CodecHandle.Release>("rd_video_decoder_close");
    private readonly CodecHandle codec = new(Open(h264 ? 1 : 0, regions ? 1 : 0), Close);

    internal static Bitmap DecodeJpeg(byte[] packet, BitmapPool? pool = null)
    {
        using var decoder = new VideoDecoder(false, false, pool);
        return decoder.Decode(StreamPacketKind.Jpeg, packet) ?? throw new InvalidDataException("Missing JPEG frame.");
    }

    internal unsafe Bitmap? Decode(StreamPacketKind kind, byte[] packet)
    {
        lock (codec)
        {
            ObjectDisposedException.ThrowIf(codec.IsClosed, this);
            int result, width, height;
            nint pixels;
            fixed (byte* bytes = packet)
                result = DecodePacket(codec, (int)kind, (nint)bytes, packet.Length, out pixels, out width, out height);
            if (result == 0) return null;
            if (result != 1 || pixels == 0 || width <= 0 || height <= 0) throw new InvalidDataException($"Failed to decode the {kind} frame.");
            var bitmap = pool?.Rent(width, height) ?? new Bitmap(width, height, BitmapPool.FrameFormat);
            try
            {
                var data = bitmap.LockBits(new Rectangle(0, 0, width, height), ImageLockMode.WriteOnly, BitmapPool.FrameFormat);
                try { NativeFrames.Copy(pixels, checked(width * 4), data, false); }
                finally { bitmap.UnlockBits(data); }
                return bitmap;
            }
            catch
            {
                if (pool == null) bitmap.Dispose(); else pool.Return(bitmap);
                throw;
            }
        }
    }

    public void Dispose() { lock (codec) codec.Dispose(); }
}
#endif
