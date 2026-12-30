using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The native trial relinquishes the ordinary GUI mutex before asking the
// installed app to display one of its existing dialogs. No job, account,
// alternate profile, activation code or desired setting crosses this boundary.
internal sealed record TrialPanel(string? Fingerprint)
{
    private const string Maintenance = "--trial-maintenance-dialog";
    private const string Support = "--trial-support-settings";

    internal static bool Requested(string[] args) => args.Any(a =>
        a.StartsWith(Maintenance, StringComparison.OrdinalIgnoreCase) ||
        a.StartsWith(Support, StringComparison.OrdinalIgnoreCase));

    internal static TrialPanel? Parse(string[] args, bool installedTrial) => !installedTrial ? null : args switch
    {
        [Support] => new(Fingerprint: null),
        [Maintenance, var fingerprint] when MaintenanceOrder.Hash(fingerprint) => new(fingerprint),
        _ => null
    };

    internal bool Approved(Dictionary<string, ControllerRoster.Row>? roster, string? self) =>
        Fingerprint is { } id && MaintenanceOrder.Hash(id) && MaintenanceOrder.Hash(self) &&
        !id.Equals(self, StringComparison.OrdinalIgnoreCase) && roster != null &&
        roster.TryGetValue(id, out var row) && row.Fingerprint == id && row.Platform == "windows";

    internal bool Available(string root)
    {
        if (NativeStandby.Busy || !new UpdateAdminStore(root).CanControl ||
            File.Exists(new SecurityMigrationStore(root).PendingSetupPath)) return false;
        if (Fingerprint == null) return true;
        var profile = InternetSettings.Load(root);
        return profile is { IsProtected: true } && profile.RelayUrl.TrimEnd('/') == WindowsFeed.Origin;
    }

    internal static int Open(string[] args)
    {
        var panel = Parse(args, NativeStandby.Trial && NativeStandby.Installed &&
            string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase));
        if (panel == null || !Environment.UserInteractive || Native.IsElevated()) return 2;
        string root = Vault.DefaultRoot;
        try
        {
            if (!panel.Available(root)) return 3;
            using var instance = SingleInstance.ForCurrentSession(false, null);
            // Never forward a device target to another process or create a
            // second workspace if a normal activation won the race.
            if (!instance.TryAcquire()) return 1;
            UiCulture.Initialize(LanguagePreference.Load(root));
            ApplicationConfiguration.Initialize();
            AppTheme.SetPreference(ThemePreference.Load(root));
            using var form = new MainForm(startAgent: false, loadSavedConnection: false) { RequestedPanel = panel };
            form.Shown += (_, _) => instance.StartListening(form.ActivateExistingWindow, form.LocalCommandAsync);
            Forms.Application.Run(form);
            return 0;
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 1; }
    }
}

public sealed partial class MainForm
{
    internal TrialPanel? RequestedPanel { get; init; }

    private async Task ShowTrialPanelAsync(TrialPanel panel)
    {
        roleController.Enabled = isUpdateAdmin;
        SelectRole(panel.Fingerprint == null ? 0 : 1);
        if (panel.Fingerprint != null) SelectControllerPage(0);
        RefreshUiState();
        Opacity = 1;
        // Finish the normal Shown/layout handlers before moving focus. Keep
        // automatic discovery suspended until this one-shot request completes.
        await Task.Yield();
        try
        {
            if (!Visible || IsDisposed || quitting || !panel.Available(root)) return;
            if (panel.Fingerprint is not { } target)
            {
                if (adminMaintenanceToggle.CanSelect) adminMaintenanceToggle.Select();
                return;
            }

            if (!PrivateInternet || !managedRoster || !OnConnectionPage || RosterBusy || supportSession || pairingBusy) return;
            var initial = selectedPeer;
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
            discoveryBusy = true;
            RefreshControllerControls();
            Dictionary<string, ControllerRoster.Row>? members;
            try { members = await ExchangeRosterAsync(timeout.Token); }
            finally { discoveryBusy = false; if (!IsDisposed) RefreshControllerControls(); }
            if (IsDisposed || !Visible || quitting || terminating || !OnConnectionPage || supportSession || pairingBusy ||
                selectedPeer != initial && selectedPeer?.Fingerprint != target) return;
            if (!panel.Available(root) || members == null || !panel.Approved(members, localReceiverFingerprint))
            {
                discoveryState.SetText(() => UiText.Get("MaintUnavailable"));
                return;
            }

            // A cached name, LAN address or stale selected row is insufficient.
            // Reconcile in memory only, then use the same menu eligibility gate.
            ControllerRoster.Reconcile(fleet, members);
            RenderPeers();
            FocusDeviceList(target);
            if (selectedPeer?.Fingerprint == target && CanMaintainComputer) ShowSelectedMaintenance();
        }
        catch (Exception ex)
        {
            System.Diagnostics.Trace.WriteLine(ex.GetType().Name);
            if (!IsDisposed) discoveryState.SetText(() => UiText.Get("MaintUnavailable"));
        }
        finally { shown = true; }
    }
}
