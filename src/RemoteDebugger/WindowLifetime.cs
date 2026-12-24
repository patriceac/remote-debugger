using System.Windows.Forms;

namespace RemoteDebugger;

public enum AgentStopReason { SupportEnded, UpdateReplacement }

internal static class WindowLifetime
{
    public static bool StartInTray(IReadOnlyCollection<string> arguments) =>
        arguments.Contains("--startup") || arguments.Contains("--machine-startup") || arguments.Contains("--resume-update");
    public static bool ExitAfterAgentStop(AgentStopReason reason) => reason == AgentStopReason.UpdateReplacement;
    public static bool RestartAfterAgentStop(AgentStopReason reason) => reason == AgentStopReason.SupportEnded;
    public static bool EnableSupportAtStartup(bool privateInternet, bool protectedProfileAvailable, bool explicitRequest) =>
        !privateInternet || protectedProfileAvailable || explicitRequest;
    public static bool HideToTray(CloseReason reason, bool explicitlyQuitting) =>
        !explicitlyQuitting && reason is CloseReason.UserClosing or CloseReason.TaskManagerClosing or CloseReason.None;
}

internal sealed class DiscoveryRefreshGate
{
    private const long RefreshIntervalMilliseconds = 5 * 60 * 1000;
    private long? nextRefreshAt;

    public bool ShouldRefresh(bool visible, bool controllerReady, long now)
    {
        if (!visible) { nextRefreshAt = null; return false; }
        return controllerReady && (nextRefreshAt is null || now >= nextRefreshAt.Value);
    }

    public void RefreshStarted(long now) => nextRefreshAt = now + RefreshIntervalMilliseconds;

    // A user switch can briefly interrupt the receiver. Only an online-to-offline transition schedules a retry.
    public void WindowsPeerLost(long now)
    {
        if (nextRefreshAt is { } due) nextRefreshAt = Math.Min(due, now + 20_000);
    }
}
