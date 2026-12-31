#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The signed host rechecks authorization and cancellation on the STA. Rust
// owns the listener, session token, retry policy and single change record.
internal sealed class NativeClipboard
{
    private delegate nint Create(out nint id);
    private unsafe delegate int Match(Session session, char* id);
    private delegate void Release(nint handle);
    private delegate long Read(Session session, long after, out nint data, out int length);
    private delegate int Capture(Session session, nint hwnd);
    private unsafe delegate int Write(Session session, nint hwnd, long version, char* data, int length, int attempt);
    private static readonly Create Start = NativeFrames.Export<Create>("rd_clipboard_begin");
    private static readonly Match Matches = NativeFrames.Export<Match>("rd_clipboard_matches");
    private static readonly Release End = NativeFrames.Export<Release>("rd_clipboard_end");
    private static readonly Read After = NativeFrames.Export<Read>("rd_clipboard_read");
    private static readonly Capture Update = NativeFrames.Export<Capture>("rd_clipboard_changed");
    private static readonly Write ApplyText = NativeFrames.Export<Write>("rd_clipboard_apply");

    private sealed class Session : SafeHandle
    {
        internal Session(out string token) : base(0, true)
        {
            SetHandle(Start(out var id));
            if (IsInvalid) throw new InvalidOperationException("Clipboard session unavailable.");
            token = Marshal.PtrToStringUni(id, 32)!;
            GC.KeepAlive(this);
        }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { End(handle); return true; }
    }

    private Session? current;
    internal bool Connected => current != null;
    internal string Begin() { Pause(); current = new(out var token); return token; }
    internal unsafe bool Active(string id)
    {
        fixed (char* p = id)
            return current != null && id.Length == 32 && Matches(current, p) == 1;
    }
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

    internal unsafe int Apply(nint hwnd, ClipboardChange change, int attempt)
    {
        fixed (char* text = change.Text)
            return ApplyText(current!, hwnd, change.Version, text, change.Text.Length, attempt) switch
            {
                0 or 1 => 0,
                > 1 and var delay => delay,
                -2 => throw new ExternalException("Clipboard is busy."),
                -1 => throw new ArgumentException("Invalid clipboard text."),
                _ => throw new ExternalException("Could not write clipboard text.")
            };
    }

    internal sealed class Window(Action<nint> changed) : IDisposable
    {
        private delegate nint CreateWindow();
        private delegate int Dispatch(int change);
        private delegate void Loop(nint hwnd, Dispatch dispatch);
        private delegate int Post(nint hwnd, int stop);
        private static readonly CreateWindow Open = NativeFrames.Export<CreateWindow>("rd_clipboard_window");
        private static readonly Loop Listen = NativeFrames.Export<Loop>("rd_clipboard_run");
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
            Exception? failure = null;
            Listen(Handle, change =>
            {
                try
                {
                    if (change != 0) changed(Handle);
                    else
                    {
                        Action? action;
                        lock (work) work.TryDequeue(out action);
                        action?.Invoke();
                    }
                    return 1;
                }
                catch (Exception ex) { failure = ex; return 0; }
            });
            if (failure != null) throw failure;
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
