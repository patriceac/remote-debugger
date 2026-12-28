using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private Dictionary<string, Dictionary<string, double>> updateTimings = new();
    private UpdateProgressTracker? connectedUpdateProgress;
    private AgentUpdateProgress? connectedUpdateReport;

    private UpdateProgressTracker CreateUpdateProgress(string device)
    {
        if (!updateTimings.TryGetValue(device, out var timings) || timings == null)
            updateTimings[device] = timings = new();
        return new(timings);
    }

    private void LoadUpdateTimings()
    {
        try
        {
            string path = Path.Combine(root, "update-timings.dpapi");
            if (File.Exists(path)) updateTimings = JsonSerializer.Deserialize<Dictionary<string, Dictionary<string, double>>>(Vault.Read(path), Json.Options) ?? new();
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.Cryptography.CryptographicException or JsonException) { }
    }

    private void SaveUpdateTimings()
    {
        try { Vault.Save(Path.Combine(root, "update-timings.dpapi"), JsonSerializer.SerializeToUtf8Bytes(updateTimings, Json.Options)); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.Cryptography.CryptographicException) { }
    }

    internal static string UpdateStepNumbers(UpdateStepProgress progress)
    {
        if (progress.Percent is { } percent)
            return UiText.Format(UiText.MeasuredUpdateProgress, percent,
                progress.Remaining is { } eta ? FormatTransferEta(eta) : UiText.CalculatingTransferEta);
        string elapsed = UiText.Format(UiText.ElapsedTime, FormatTransferEta(progress.Elapsed));
        return progress.Remaining is { } estimate
            ? elapsed + " · " + UiText.Format(UiText.EstimatedUpdateProgress, FormatTransferEta(estimate)) : elapsed;
    }

    private static Rectangle UpdateProgressBounds(Rectangle track, UpdateStepProgress progress)
    {
        if (progress.Percent is { } percent) return track with { Width = track.Width * percent / 100 };
        int width = Math.Max(1, track.Width / 4);
        double phase = (Environment.TickCount64 % 2000) / 2000d;
        return new(track.X + (int)((track.Width - width) * phase), track.Y, width, track.Height);
    }

    private void RefreshUpdateProgress()
    {
        var fleetUpdate = SelectedFleetUpdate;
        var tracker = fleetUpdate != null ? fleetProgress.GetValueOrDefault(DeviceKey(fleetUpdate.Peer)) : connectedUpdateProgress;
        string? stage = fleetUpdate?.State ?? connectedUpdateReport?.Stage;
        if (tracker == null || stage == null) return;
        var progress = tracker.Snapshot();
        updateProgressFill.Dock = System.Windows.Forms.DockStyle.None;
        updateProgressFill.Bounds = UpdateProgressBounds(updateProgressTrack.ClientRectangle, progress);
        updateProgressText.SetText(ConnectionStageTitle(stage));
        updateExplanation.SetText(stage switch
        {
            "transferring" when fleetUpdate is { IndependentUpdater: true } => $"{fleetUpdate.Percent}% · {fleetUpdate.Detail}",
            "transferring" => fleetUpdate?.Detail ?? UpdateProgressDescription(connectedUpdateReport!),
            "checking" => fleetUpdate?.Detail is { Length: > 0 } detail ? detail : UiText.Get("ConnectionConfirmationPending"),
            "restarting" => UiText.Get("ConnectionWaitingForComputer"),
            _ => UiText.Get("ConnectionPreparingHelp")
        });
        updateElapsed.SetText(FormatTransferEta(tracker.Elapsed));
        remainingCaption.SetText(() => UiText.Get(progress.Estimated ? "ConnectionEstimatedRemaining" : "ConnectionRemaining"));
        updateRemaining.SetText(progress.Remaining is { } eta ? FormatTransferEta(eta) : "—");
        updateTimeline.SetProgress(stage, tracker.CompletedStages,
            tracker.RemainingFor("restarting") is { } restartEta ? FormatTransferEta(restartEta) : "—",
            tracker.RemainingFor("finalizing") is { } reconnectEta ? FormatTransferEta(reconnectEta) : "—");
        updateProgressTrack.AccessibleName = updateProgressText.Text + " · " + UpdateStepNumbers(progress);
    }

    private static string ConnectionStageTitle(string stage) => stage switch
    {
        "checking" => UiText.CheckingVersion,
        "transferring" => UiText.Get("ConnectionTransferring"), "verifying" => UiText.Get("ConnectionVerifying"),
        "restarting" => UiText.Get("ConnectionRestarting"), "finalizing" => UiText.Reconnecting, "complete" => UiText.VersionSynchronized,
        _ => UiText.PreparingUpdate
    };
}
