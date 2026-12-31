#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeCliStream
{
    private delegate int Report(byte[] input, nuint length, [Out] byte[] output, nuint capacity);
    private static readonly Report Reduce = NativeFrames.Export<Report>("rd_cli_stream_report");
    private sealed record Sample(long Sequence, double Arrival, double Capture, double Copy, double Jpeg, int Length, string Hash);

    internal static async Task<int> RunAsync(RemoteClient remote, NativeStartup.Job job, CancellationToken ct)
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
        var input = JsonSerializer.SerializeToUtf8Bytes(new
        {
            samples, fps, delay, seconds = elapsed.Elapsed.TotalSeconds,
            cpu = (self.TotalProcessorTime - cpu).TotalSeconds, cores = Environment.ProcessorCount,
            last.Geometry, last.EncodedWidth, last.EncodedHeight
        }, Json.Options);
        var output = new byte[checked(input.Length + 2048)];
        int count = Reduce(input, (nuint)input.Length, output, (nuint)output.Length);
        if (count <= 0 || count > output.Length) throw new InvalidDataException("Invalid stream report.");
        string report = Encoding.UTF8.GetString(output, 0, count);
        string reportPath = job.Report;
        if (reportPath.Length > 0) await File.WriteAllTextAsync(reportPath, report, ct);
        Console.WriteLine(report);
        return 0;
    }
}
#endif
