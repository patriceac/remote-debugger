#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeCliStream
{
    private sealed record Sample(long Sequence, double Arrival, double Capture, double Copy, double Jpeg, int Length, string Hash);

    internal static async Task<object> CollectAsync(RemoteClient remote, NativeStartup.Job job, CancellationToken ct)
    {
        int seconds = job.Seconds, fps = job.Fps, delay = job.Delay;
        var samples = new List<Sample>();
        ScreenFrame? last = null;
        var elapsed = Stopwatch.StartNew();
        using var duration = CancellationTokenSource.CreateLinkedTokenSource(ct);
        duration.CancelAfter(TimeSpan.FromSeconds(seconds));
        using var self = Process.GetCurrentProcess();
        var cpu = self.TotalProcessorTime;
        try
        {
            await remote.StreamAsync(async frame =>
            {
                last = frame;
                samples.Add(new(frame.Sequence, elapsed.Elapsed.TotalMilliseconds, frame.CaptureEncodeMs,
                    frame.CopyMs, frame.JpegMs, frame.Data.Length, Safety.Hash(frame.Data)));
                if (delay > 0) await Task.Delay(delay, duration.Token);
            }, fps, job.Monitor, seconds + 2, duration.Token);
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested && last != null) { }
        if (last == null) throw new IOException("No stream frame received.");
        string framePath = job.LastFrame;
        if (framePath.Length > 0) await File.WriteAllBytesAsync(framePath, Convert.FromBase64String(last.Data), ct);

        // Only timing samples and hashes cross the boundary, never the JPEGs.
        return new
        {
            samples, fps, delay, seconds = elapsed.Elapsed.TotalSeconds,
            cpu = (self.TotalProcessorTime - cpu).TotalSeconds, cores = Environment.ProcessorCount,
            last.Geometry, last.EncodedWidth, last.EncodedHeight
        };
    }
}
#endif
