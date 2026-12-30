#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace RemoteDebugger;

// A sampler belongs to one ResourceSampling instance. The two host locks protect
// independent baselines and allow process and system reads to run concurrently.
internal static class NativeResources
{
    private delegate nint Open();
    private delegate void Close(nint sampler);
    private delegate int Visit(uint pid, nint name, int nameLength, ulong start, double cpu, nuint bytes,
        nint title, int titleLength, int responding, int reason);
    private delegate uint SampleProcesses(ProcessSampler state, int processors, Visit visit, out double elapsed);
    private delegate void SampleSystem(SystemSampler state, double ms, out Totals totals);
    private delegate uint ReadVolumes([Out, MarshalAs(UnmanagedType.LPArray, SizeConst = 26)] Volume[] drives, out uint mask);
    private static readonly SampleProcesses Processes = NativeFrames.Export<SampleProcesses>("rd_process_sample");
    private static readonly SampleSystem SystemTotals = NativeFrames.Export<SampleSystem>("rd_system_sample");
    private static readonly ReadVolumes Volumes = NativeFrames.Export<ReadVolumes>("rd_volumes");

    [StructLayout(LayoutKind.Sequential)]
    internal struct Totals
    {
        internal double Cpu, Disk, Gpu;
        internal ulong TotalPhysical, AvailablePhysical;
        internal int HasMemory;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct Volume { internal ulong Total, Free; internal int Ready; }

    internal sealed class ProcessSampler() : Sampler("process");
    internal sealed class SystemSampler() : Sampler("system");
    internal abstract class Sampler : SafeHandle
    {
        private readonly Close close;
        protected Sampler(string kind) : base(0, true)
        {
            close = NativeFrames.Export<Close>($"rd_{kind}_close");
            SetHandle(NativeFrames.Export<Open>($"rd_{kind}_open")());
        }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { close(handle); return true; }
    }

    internal static object[] ReadProcesses(ProcessSampler state, int processors, CancellationToken ct, out double elapsed)
    {
        var result = new List<object>();
        Exception? error = null;
        int Add(uint pid, nint name, int nameLength, ulong start, double cpu, nuint bytes,
            nint title, int titleLength, int responding, int reason)
        {
            try
            {
                ct.ThrowIfCancellationRequested();
                bool ok = reason == 0;
                result.Add(new
                {
                    pid = (int)pid,
                    name = nameLength > 0 ? Marshal.PtrToStringUni(name, nameLength) : "<unavailable>",
                    startUtc = ok ? DateTime.FromFileTimeUtc((long)start) : (DateTime?)null,
                    cpuPercentTotalMachine = ok && cpu >= 0 ? cpu : (double?)null,
                    workingSetBytes = ok ? (long)bytes : (long?)null,
                    window = !ok ? null : titleLength == 0 ? "" : Marshal.PtrToStringUni(title, titleLength),
                    responding = responding >= 0 ? responding != 0 : (bool?)null,
                    unavailableReason = ok ? null : reason == 2 ? nameof(InvalidOperationException) : nameof(Win32Exception)
                });
                return 0;
            }
            catch (Exception ex) { error = ex; return 1; } // Do not unwind through native code.
        }
        uint status = Processes(state, processors, Add, out elapsed);
        if (error != null) System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(error);
        if (status != 0) throw new Win32Exception((int)status);
        return result.ToArray();
    }

    internal static Totals ReadSystem(SystemSampler state, double ms)
    {
        SystemTotals(state, ms, out var totals);
        return totals;
    }

    internal static object ReadDrives()
    {
        var entries = new Volume[26];
        uint status = Volumes(entries, out var mask);
        if (status != 0) throw new IOException("Unable to enumerate drives.", new Win32Exception((int)status));
        return Enumerable.Range(0, entries.Length).Where(i => (mask & (1u << i)) != 0).Select(i =>
        {
            var v = entries[i];
            bool ready = v.Ready != 0;
            return new { name = $"{(char)('A' + i)}:\\", ready,
                totalBytes = ready ? (long)v.Total : (long?)null, freeBytes = ready ? (long)v.Free : (long?)null };
        }).ToArray();
    }
}
#endif
