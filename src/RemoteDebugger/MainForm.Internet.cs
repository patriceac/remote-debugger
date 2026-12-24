using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Label internetState = new WorkspaceLabel { Name = "internetState", AutoSize = true, ForeColor = SecondaryText };
    private string? internetSetupError;
    private bool internetConfigured;
    private bool machineReceiver;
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

    private void UpdatePrivateAgentState()
    {
        if (machineReceiver)
        {
            enableSupport.Visible = pairingCountdownText.Visible = false;
            agentHeading.SetText(() => presenceView ? UiText.GiveReady : UiText.AgentUnavailable);
            agentSubtitle.SetText(() => presenceView ? UiText.GiveWaiting : UiText.NoActiveConnection);
            agentSessionNote.SetText(() => presenceView ? UiText.Get("GiveAuthorizedOnly") : UiText.PcNoLongerAccessible);
            agentNetworkState.SetText(() => presenceView ? UiText.Ready : UiText.Inactive);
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
        bool ready = IsAgentReadyForSupport(active, agent?.Internet?.Connected == true, agentNetworkPrepared);
        agentHeading.SetText(() => agentIdle ? UiText.SupportEnded : ready ? UiText.Get("GiveReady") : active ? UiText.Preparing : UiText.EnableOnThisPc);
        agentEyebrow.SetText(() => UiText.GiveControl);
        agentSubtitle.SetText(() => needsSetup && serviceSetupRequired ? UiText.WindowsPermissionOnce :
            ready ? UiText.Get("GiveWaiting") : active ? UiText.Get("GivePreparing") : UiText.PrivateEnableInstructions);
        agentState.SetText(() => active ? UiText.WaitingForConnection : UiText.NoActiveConnection);
        agentSessionNote.SetText(() => active ? UiText.Get("GiveAuthorizedOnly") : UiText.PcNoLongerAccessible);
        bool relayConnected = agent?.Internet?.Connected == true;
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
            : relay?.Connected == true ? UiText.InternetReady
            : relay?.Error.Length > 0 ? UiText.InternetRetrying : UiText.InternetConnecting);
        internetState.ForeColor = relay?.Connected == true ? ConnectedText : SecondaryText;
    }
}
