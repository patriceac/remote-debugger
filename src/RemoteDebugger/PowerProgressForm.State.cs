namespace RemoteDebugger;

internal sealed partial class PowerProgressForm
{
    private enum ProgressEvent { Countdown = 1, Reconnect, Finish, Stage, Cancel, Tick }
    private enum ProgressAction { None, Cancel, Close }
    private enum ClockMode { Elapsed, Countdown, Reconnect, Finished }
    private enum Heading { Preparing, Restarting, Reconnecting, Ready }
    private enum Note { Expectation, SignIn, None }

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct Progress
    {
        internal long Started, Deadline, Duration, Ticks;
        internal float Fraction;
        internal ClockMode Clock;
        internal int Cancelled, Stage;
        internal Heading Heading;
        internal Note Note;
    }

    private Progress progress = new() { Started = DateTimeOffset.UtcNow.UtcTicks };
    public bool Finished => progress.Clock == ClockMode.Finished;

#if RD_NATIVE_DESKTOP
    private delegate ProgressAction Advance(ref Progress state, ProgressEvent action, long now, long value);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_power_progress");
    private ProgressAction UpdateProgress(ProgressEvent action, long value = 0) =>
        Step(ref progress, action, DateTimeOffset.UtcNow.UtcTicks, value);
#else
    private ProgressAction UpdateProgress(ProgressEvent action, long value = 0)
    {
        if (Finished) return action == ProgressEvent.Cancel ? ProgressAction.Close : ProgressAction.None;
        long now = DateTimeOffset.UtcNow.UtcTicks;
        switch (action)
        {
            case ProgressEvent.Cancel:
                if (progress.Cancelled != 0) return ProgressAction.None;
                progress.Cancelled = 1;
                return ProgressAction.Cancel;
            case ProgressEvent.Finish:
                progress.Clock = ClockMode.Finished;
                progress.Stage = 6;
                progress.Heading = Heading.Ready;
                progress.Note = Note.None;
                progress.Fraction = 1;
                progress.Ticks = 0;
                return ProgressAction.None;
            case ProgressEvent.Stage:
                progress.Stage = (int)value;
                progress.Heading = value switch { 0 => Heading.Preparing, 1 => Heading.Restarting, _ => Heading.Reconnecting };
                progress.Note = value switch { < 3 => Note.Expectation, 3 => Note.SignIn, _ => Note.None };
                return ProgressAction.None;
            case ProgressEvent.Countdown or ProgressEvent.Reconnect:
                progress.Clock = action == ProgressEvent.Countdown ? ClockMode.Countdown : ClockMode.Reconnect;
                progress.Deadline = value;
                progress.Duration = value - now;
                break;
        }
        progress.Ticks = progress.Clock == ClockMode.Elapsed ? now - progress.Started : Math.Max(0, progress.Deadline - now);
        progress.Fraction = progress.Duration > 0 ? (float)Math.Clamp((double)progress.Ticks / progress.Duration, 0, 1) : 0;
        return ProgressAction.None;
    }
#endif
}
