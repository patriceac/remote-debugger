using RemoteDebugger.Core;
using System.Text.Json;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Label internetState = new WorkspaceLabel { Name = "internetState", AutoSize = true, ForeColor = SecondaryText };
    private string? internetSetupError;
    private bool internetConfigured;
    private bool machineReceiver;
    private bool NativeMachineReceiver => machineReceiver && !presenceView && NativeStandby.Installed;
    private long nextPresenceCheck;
    private bool PrivateInternet => internetConfigured;
    private bool managedRoster;
    private bool privateSupportEnabled;
    private bool serviceSetupRequired;
    private readonly Forms.Button enableSupport = Button(() => UiText.EnableOnThisPc, "enableSupport", 200, primary: true);

    private bool HasConfiguredPrivateSupport()
    {
        if (!PrivateInternet || File.Exists(new SecurityMigrationStore(root).PendingSetupPath)) return false;
        try { return InternetSettings.Load(root) is { } settings && !PrivateAccess.IsRemoved(root, settings); }
        catch { return false; }
    }

    private async Task EnablePrivateSupportAsync()
    {
        if (new SecurityMigrationStore(root).CanUnlock) { ShowSecuritySetup(); return; }
        if (machineReceiver || agent?.Session.HasPaired == true || InstallingUpdate) return;
        enableSupport.Enabled = false;
        try
        {
            var status = await SupportPlatform.GetStatusAsync();
            if (quitting || agent?.Session.HasPaired == true || InstallingUpdate) return;
            if (!status.Available) status = await SupportPlatform.ProvisionAsync(enableSupport: true);
            if (quitting || agent?.Session.HasPaired == true || InstallingUpdate) return;
            if (!status.Available) throw new IOException(status.Message);
            privateSupportEnabled = true; internetSetupError = null;
            agent?.Dispose(); agent = null; agentIdle = false;
            StartAgent(); await PrepareAgentAsync();
        }
        catch (Exception ex) { internetSetupError = ex.Message; }
        finally { enableSupport.Enabled = true; RefreshUiState(); }
    }

    // Alternate logins cannot use the owner's broker. This hint only reports readiness.
    // The local administrator and broker still validate their own sharing decisions.
    internal static (string Scope, bool RelayConnected)? VerifiedMachinePresence(byte[]? data, int session, uint active, Action<int> verify)
    {
        if (data is not { Length: > 0 and <= 512 } || session <= 0 || session != active) return null;
        using var state = JsonDocument.Parse(data);
        var value = state.RootElement;
        int pid = value.Int("pid");
        string scope = value.Str("scope");
        if (pid <= 0 || value.Int("sessionId") != session || !AgentServer.ValidPrivateIdentity(scope) ||
            !value.TryGetProperty("ready", out var ready) || ready.ValueKind != JsonValueKind.True) return null;
        verify(pid);
        return (scope, value.TryGetProperty("relayConnected", out var relay) && relay.ValueKind == JsonValueKind.True);
    }

    private static (string Scope, bool RelayConnected)? ReadMachinePresence()
    {
        try
        {
            using var self = System.Diagnostics.Process.GetCurrentProcess();
            using var key = Microsoft.Win32.Registry.LocalMachine.OpenSubKey(@"SOFTWARE\RemoteDebugger\Standby");
            if (InteractiveProcessLauncher.SessionLocked(self.SessionId) == false)
                return VerifiedMachinePresence(key?.GetValue("Presence") as byte[], self.SessionId,
                    InteractiveProcessLauncher.ActiveConsoleSessionId, ServiceProcessIdentity.VerifyStandby);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.Security.SecurityException or
            System.ComponentModel.Win32Exception or InvalidOperationException or JsonException or FormatException) { }
        return null;
    }

    private void RefreshMachinePresence(bool force = false)
    {
        if (!NativeMachineReceiver || !Visible || !force && Environment.TickCount64 < nextPresenceCheck) return;
        nextPresenceCheck = Environment.TickCount64 + 2000;
        string? scope = ReadMachinePresence()?.Scope;
        bool changed = WindowsSharingScope != scope;
        WindowsSharingScope = scope;
        allUsers.Checked = WindowsSharing.Enabled(scope);
        if (changed) layoutAgent?.Invoke();
    }

    private void UpdatePrivateAgentState()
    {
        if (machineReceiver)
        {
            RefreshMachinePresence();
            bool machineReady = presenceView || NativeMachineReceiver && WindowsSharingScope != null;
            enableSupport.Visible = pairingCountdownText.Visible = false;
            agentHeading.SetText(() => machineReady ? UiText.GiveReady : UiText.AgentUnavailable);
            agentSubtitle.SetText(() => machineReady ? UiText.GiveWaiting : UiText.NoActiveConnection);
            agentSessionNote.SetText(() => machineReady ? UiText.Get("GiveAuthorizedOnly") : UiText.PcNoLongerAccessible);
            agentNetworkState.SetText(() => machineReady ? UiText.Ready : UiText.Inactive);
            return;
        }
        if (agent is { SupportEnabled: false }) { enableSupport.Visible = false; return; }
        CurrentPairingCode = null;
        bool active = agent != null && !agentIdle;
        bool relayUnavailable = agent?.Internet?.Error.Length > 0;
        bool needsSetup = active && !agentNetworkPrepared && (relayUnavailable || serviceSetupRequired);
        restartAgent.Visible = false; copyAgentCode.Visible = false;
        bool updateOngoing = agent != null && !agentIdle && MainForm.IsOngoingUpdate(agent.UpdateProgress);
        enableSupport.Visible = !updateOngoing && agent?.Session.HasPaired != true &&
            ((!active && !privateSupportEnabled) || needsSetup);
        pairingCountdownText.Visible = agentIdle || updateOngoing || agent?.Session.Connected == true && agent.Operations.FileTransfer != null;
        if (agent?.Session.HasPaired == true || updateOngoing) return;
        bool ready = IsAgentReadyForSupport(active, agent?.RelayConnected == true, agentNetworkPrepared);
        agentHeading.SetText(() => agentIdle ? UiText.SupportEnded : ready ? UiText.Get("GiveReady") : active ? UiText.Preparing : UiText.EnableOnThisPc);
        agentEyebrow.SetText(() => UiText.GiveControl);
        agentSubtitle.SetText(() => needsSetup && serviceSetupRequired ? UiText.WindowsPermissionOnce :
            ready ? UiText.Get("GiveWaiting") : active ? UiText.Get("GivePreparing") : UiText.PrivateEnableInstructions);
        agentState.SetText(() => active ? UiText.WaitingForConnection : UiText.NoActiveConnection);
        agentSessionNote.SetText(() => active ? UiText.Get("GiveAuthorizedOnly") : UiText.PcNoLongerAccessible);
        bool relayConnected = agent?.RelayConnected == true;
        agentNetworkState.SetText(() => relayConnected ? UiText.Ready : agentNetworkPrepared ? UiText.LanFallbackReady : active ? UiText.Preparing : UiText.Inactive);
        agentNetworkState.ForeColor = relayConnected || agentNetworkPrepared ? ConnectedText : SecondaryText;
        SetFooterMessage(() => agentIdle ? UiText.SupportEnded : active ? UiText.WaitingForConnection : UiText.NoActiveConnection);
        setupNotice.Visible = false;
    }

    private void LoadInternetMode()
    {
        if (presenceView) { machineReceiver = internetConfigured = true; return; }
        try
        {
            var settings = InternetSettings.Load(root);
            bool pending = File.Exists(new SecurityMigrationStore(root).PendingSetupPath);
            machineReceiver = !loopbackOnly && settings == null && !pending && UnattendedSupport.UsesMachineReceiver(root);
            internetConfigured = settings != null || pending || machineReceiver;
            managedRoster = settings?.SecurityId.Length > 0;
        }
        catch (Exception ex) { internetSetupError = ex.Message; }
    }

    private void UpdateInternetState()
    {
        var relay = agent?.Internet;
        internetState.SetText(() => internetSetupError != null ? UiText.InternetUnavailable + ": " + internetSetupError
            : loopbackOnly ? UiText.LocalOnly
            : !internetConfigured ? UiText.InternetSetupRequired
            : agentIdle ? UiText.SupportEnded
            : agent == null ? UiText.Inactive
            : !agent.SupportEnabled ? UiText.AdminMaintenanceDisabled
            : agent.RelayConnected ? UiText.InternetReady
            : relay?.Error.Length > 0 ? UiText.InternetRetrying : UiText.InternetConnecting);
        internetState.ForeColor = agent?.RelayConnected == true ? ConnectedText : SecondaryText;
    }
}
