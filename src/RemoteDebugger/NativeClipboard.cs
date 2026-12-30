#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The signed host retains authorization, cancellation and the RPC session id.
// The Rust listener owns clipboard I/O and the single in-memory change record.
internal sealed class NativeClipboard
{
    private delegate nint Create();
    private delegate void Release(nint handle);
    private delegate long Read(Session session, long after, out nint data, out int length);
    private delegate int Capture(Session session, nint hwnd);
    private unsafe delegate int Write(Session session, nint hwnd, long version, char* data, int length);
    private static readonly Create Start = NativeFrames.Export<Create>("rd_clipboard_begin");
    private static readonly Release End = NativeFrames.Export<Release>("rd_clipboard_end");
    private static readonly Read After = NativeFrames.Export<Read>("rd_clipboard_read");
    private static readonly Capture Update = NativeFrames.Export<Capture>("rd_clipboard_changed");
    private static readonly Write ApplyText = NativeFrames.Export<Write>("rd_clipboard_apply");

    private sealed class Session : SafeHandle
    {
        internal Session() : base(0, true) => SetHandle(Start());
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }
    }

    private Session? current;
    internal bool Connected => current != null;
    internal void Begin() { Pause(); current = new(); }
    internal void Pause() { current?.Dispose(); current = null; }
    internal bool Changed(nint hwnd) => Update(current!, hwnd) == 1;
    internal ClipboardChange? LatestAfter(long after)
    {
        long version = After(current!, after, out var data, out int len);
        if (version == 0) return null;
        if (data == 0 || len is < 0 or > SessionClipboard.MaximumTextLength)
            throw new InvalidDataException("Invalid clipboard record.");
        var text = len == 0 ? string.Empty : Marshal.PtrToStringUni(data, len)!;
        GC.KeepAlive(current);
        return new(version, text);
    }

    internal unsafe bool Apply(nint hwnd, ClipboardChange change)
    {
        fixed (char* text = change.Text)
            return ApplyText(current!, hwnd, change.Version, text, change.Text.Length) switch
            {
                0 or 1 => true,
                -2 => false,
                -1 => throw new ArgumentException("Invalid clipboard text."),
                _ => throw new ExternalException("Could not write clipboard text.")
            };
    }

    internal sealed class Window(Action<nint> changed) : IDisposable
    {
        private delegate int Next(nint hwnd);
        private delegate int Post(nint hwnd, int stop);
        private static readonly Create Open = NativeFrames.Export<Create>("rd_clipboard_window");
        private static readonly Next Wait = NativeFrames.Export<Next>("rd_clipboard_next");
        private static readonly Post Notify = NativeFrames.Export<Post>("rd_clipboard_post");
        private static readonly Release Destroy = NativeFrames.Export<Release>("rd_clipboard_destroy");
        private readonly Queue<Action> work = new();
        private bool closing;
        internal nint Handle { get; private set; } = Open();

        internal void BeginInvoke(Action action)
        {
            lock (work)
            {
                if (closing || Handle == 0 || Notify(Handle, 0) == 0)
                    throw new InvalidOperationException("Clipboard listener unavailable.");
                work.Enqueue(action);
            }
        }

        internal void Run()
        {
            while (true)
            {
                int message = Wait(Handle);
                if (message == 0) return;
                if (message == 1) { changed(Handle); continue; }
                Action? action;
                lock (work) work.TryDequeue(out action);
                action?.Invoke();
            }
        }
        internal void Close()
        {
            lock (work)
            {
                closing = true;
                if (Handle != 0) Notify(Handle, 1);
            }
        }
        public void Dispose()
        {
            lock (work)
            {
                if (Handle != 0) Destroy(Handle);
                Handle = 0;
            }
        }
    }
}
#endif
