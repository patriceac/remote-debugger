using System.Runtime.InteropServices;

namespace RemoteDebugger;

// Windows background mode lowers I/O priority as well as CPU priority.
internal sealed class BackgroundWork : IDisposable
{
    [DllImport("kernel32.dll")] private static extern nint GetCurrentProcess();
    [DllImport("kernel32.dll")] private static extern nint GetCurrentThread();
    [DllImport("kernel32.dll")] private static extern bool SetPriorityClass(nint process, int priority);
    [DllImport("kernel32.dll")] private static extern bool SetThreadPriority(nint thread, int priority);

    private readonly bool process;
    private bool active;
    private BackgroundWork(bool process)
    {
        this.process = process;
        active = Set(true);
    }

    // Only the dedicated updater may span awaits. A pool thread must exit on the same thread.
    internal static BackgroundWork ForProcess() => new(true);
    internal static BackgroundWork ForThread() => new(false);
    private bool Set(bool begin) => process
        ? SetPriorityClass(GetCurrentProcess(), begin ? 0x100000 : 0x200000)
        : SetThreadPriority(GetCurrentThread(), begin ? 0x10000 : 0x20000);

    public void Dispose()
    {
        if (active && Set(false)) active = false;
    }
}
