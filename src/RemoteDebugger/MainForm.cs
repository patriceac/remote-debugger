using System.Diagnostics;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

/// <summary>
/// The visible support workspace. The form deliberately keeps the safety-critical
/// session state in the header and footer while each page owns its working surface.
/// </summary>
public sealed partial class MainForm : Forms.Form
{
    private static readonly Color Canvas = Color.FromArgb(245, 250, 252);
    private static readonly Color Surface = Color.White;
    private static readonly Color Rail = Color.FromArgb(23, 40, 51);
    private static readonly Color RailSecondary = Color.FromArgb(168, 186, 194);
    private static readonly Color PrimaryText = Color.FromArgb(9, 18, 38);
    private static readonly Color SecondaryText = Color.FromArgb(109, 135, 172);
    private static readonly Color Divider = Color.FromArgb(218, 230, 237);
    private static readonly Color SelectedRail = Color.FromArgb(31, 72, 85);
    private static readonly Color Teal = Color.FromArgb(0, 153, 165);
    private static readonly Color TealHover = Color.FromArgb(7, 108, 112);
    private static readonly Color ConnectedText = Color.FromArgb(32, 107, 69);
    private static readonly Color ConnectedBack = Color.FromArgb(227, 243, 233);
    private static readonly Color WarningText = Color.FromArgb(139, 94, 18);
    private static readonly Color WarningBack = Color.FromArgb(255, 242, 219);
    private static readonly Color DestructiveText = Color.FromArgb(184, 61, 73);
    private static readonly Color DestructiveBack = Color.FromArgb(255, 240, 241);

    private readonly PageSwitcher rolePages = new() { Dock = Forms.DockStyle.Fill, NavigationVisible = false, Margin = Forms.Padding.Empty };
    private readonly PageSwitcher controllerPages = new() { Dock = Forms.DockStyle.Fill, NavigationVisible = false };
    private readonly Forms.TableLayoutPanel shell = new() { Dock = Forms.DockStyle.Fill, ColumnCount = 2, RowCount = 3 };
    private readonly Forms.Panel rail = new() { Dock = Forms.DockStyle.Fill, BackColor = Rail, Margin = Forms.Padding.Empty };
    private readonly Forms.Panel header = new() { Dock = Forms.DockStyle.Fill, BackColor = Surface, Margin = Forms.Padding.Empty };
    private readonly Forms.Panel footer = new() { Dock = Forms.DockStyle.Fill, BackColor = Surface, Margin = Forms.Padding.Empty };
    private readonly Forms.Control connectionFooterIcon = UiGlyph.Icon(UiGlyph.Shield, 20, Color.FromArgb(135, 148, 161));
    private readonly Forms.TableLayoutPanel footerContent = new() { Dock = Forms.DockStyle.Fill, ColumnCount = 2, RowCount = 1, Padding = new Forms.Padding(24, 0, 24, 0) };
    private readonly Forms.Label headerTitle = new WorkspaceLabel() { Name = "headerTitle", WrapText = false, AutoSize = true, ForeColor = PrimaryText };
    private readonly Forms.Label headerSubtitle = new WorkspaceLabel() { Name = "headerSubtitle", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Panel statusPill = new ViewerStatusPill { Name = "connectionStatus", Height = 34, Width = 106 };
    private readonly Forms.Label statusDot = new() { AutoSize = true, Text = "●", Font = new Font("Segoe UI", 9), Margin = new Forms.Padding(10, 7, 4, 0) };
    private readonly Forms.Label statusLabel = new() { AutoSize = true, Font = new Font("Segoe UI", 9.5F), Margin = new Forms.Padding(0, 7, 8, 0) };
    private readonly Forms.Button terminateSession = Button(() => UiText.EndSupport, "terminateSession", destructive: true);
    private readonly Forms.Label footerLeft = new() { Name = "footerStatus", Dock = Forms.DockStyle.Fill, TextAlign = ContentAlignment.MiddleLeft, ForeColor = SecondaryText, Font = new Font("Segoe UI", 11.5F) };
    private readonly Forms.Label footerRight = new() { Name = "footerDetail", Dock = Forms.DockStyle.Fill, TextAlign = ContentAlignment.MiddleRight, ForeColor = SecondaryText, Font = new Font("Segoe UI", 11.5F) };

    private readonly Forms.Button roleAgent = RailButton(() => UiText.GiveControl, "roleAgent");
    private readonly Forms.Button roleController = RailButton(() => UiText.TakeControl, "roleController");
    private readonly Forms.Label controllerNavCaption = RailCaption(() => UiText.WorkspaceCaption);
    private readonly Forms.Button navConnection = RailSubButton(() => UiText.Connection, "navConnection");
    private readonly Forms.Button navScreen = RailSubButton(() => UiText.RemoteScreen, "navScreen");
    private readonly Forms.Button navProcesses = RailSubButton(() => UiText.Processes, "navProcesses");
    private readonly Forms.Button navFiles = RailSubButton(() => UiText.Files, "navFiles");
    private readonly Forms.Button navAdvancedTools = RailSubButton(() => UiText.Get("AdvancedTools"), "navAdvancedTools");
    private readonly Forms.Button navDiagnostics = RailSubButton(() => UiText.Diagnostics, "navDiagnostics");
    private bool advancedToolsExpanded;

    // Agent screen.
    private readonly Forms.Label agentEyebrow = Eyebrow(() => UiText.PairingCodeCaption);
    private readonly Forms.Label agentHeading = new WorkspaceLabel() { Name = "agentHeading", AutoSize = true, Dock = Forms.DockStyle.Fill, Font = new Font("Segoe UI", 32, FontStyle.Bold), ForeColor = PrimaryText }.WithText(() => UiText.ShareCode);
    private readonly Forms.Label agentSubtitle = new WorkspaceLabel() { Name = "agentSubtitle", AutoSize = true, Dock = Forms.DockStyle.Fill, Font = new Font("Segoe UI", 13), ForeColor = SecondaryText }.WithText(() => UiText.EnterCodeOnController);
    private readonly Forms.Label agentPairCode = new WorkspaceLabel() { Name = "agentPairCode", AutoSize = true, Text = "— — —", Font = new Font("Consolas", 42, FontStyle.Bold), ForeColor = PrimaryText };
    private readonly Forms.Button copyAgentCode = Button(() => UiText.Copy, "copyAgentCode", 86);
    private readonly Forms.Button restartAgent = Button(() => UiText.NewSupport, "restartAgent", primary: true);
    private bool agentIdle;
    private readonly Forms.ProgressBar pairingCountdown = new() { Name = "pairingCountdown", Minimum = 0, Maximum = 300, Value = 0, Height = 4, Style = Forms.ProgressBarStyle.Continuous };
    private readonly Forms.Label pairingCountdownText = new WorkspaceLabel() { Name = "pairingCountdownText", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Label agentState = new WorkspaceLabel() { Name = "agentState", AutoSize = true, ForeColor = PrimaryText };
    private readonly Forms.Label agentNetworkState = new() { Name = "agentNetworkState", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Label agentSleepState = new() { Name = "agentSleepState", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Label agentMaintenanceState = new() { Name = "agentMaintenanceState", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.CheckBox adminMaintenanceToggle = new AgentMaintenanceSwitch
    {
        Name = "adminMaintenanceToggle", AutoSize = true, ForeColor = PrimaryText,
        Margin = new Forms.Padding(8, 2, 0, 0)
    };
    private readonly Forms.Label agentSessionNote = new WorkspaceLabel() { Name = "agentSessionNote", AutoSize = true, ForeColor = SecondaryText, MaximumSize = new Size(620, 0) };
    private readonly Forms.Panel setupNotice = new() { Name = "agentSetupNotice", AutoSize = true, Visible = false, Padding = new Forms.Padding(12), BackColor = WarningBack };
    private readonly Forms.Label setupNoticeText = new() { AutoSize = true, ForeColor = WarningText, MaximumSize = new Size(440, 0) };
    private readonly Forms.Button preparePlatform = Button(() => UiText.EnableOnThisPc, "preparePlatform", 148);
    private readonly Forms.Label agentFingerprint = new() { Name = "agentFingerprint", AutoSize = true, ForeColor = SecondaryText, MaximumSize = new Size(720, 0) };
    private readonly Forms.Label agentLog = new() { Name = "agentLog", AutoSize = true, ForeColor = SecondaryText, MaximumSize = new Size(720, 0) };

    // Connection screen.
    private readonly RememberedListView peers = new() { Name = "peers", Dock = Forms.DockStyle.Fill, View = Forms.View.Details, FullRowSelect = true, HideSelection = false, MultiSelect = false, BorderStyle = Forms.BorderStyle.None, BackColor = Surface, LogicalRowHeight = 44, FitColumnsToWidth = false };
    private readonly Forms.TextBox host = TextBox("host");
    private readonly Forms.TextBox code = TextBox("pairCode");
    private readonly Forms.Button pairButton = Button(() => UiText.Connect, "pair", 110, primary: true);
    private readonly Forms.Button updateClientButton = Button(() => UiText.UpdateClient, "updateClient", 150);
    private readonly Forms.Button discoverButton = Button(() => UiText.Refresh, "discover", 92);
    private readonly Forms.Label connectionState = new WorkspaceLabel() { Name = "connectionFormState", AutoSize = true, ForeColor = SecondaryText, MaximumSize = new Size(460, 0) };
    private readonly Forms.TableLayoutPanel updateProgressArea = new ConnectionLayoutPanel { Dock = Forms.DockStyle.Top, AutoSize = true, ColumnCount = 1, RowCount = 0, Margin = Forms.Padding.Empty, Visible = false };
    private readonly Forms.Panel updateProgressTrack = new() { Name = "updateProgress", Dock = Forms.DockStyle.Fill, BackColor = Divider, Margin = new Forms.Padding(0, 0, 0, 4) };
    private readonly Forms.Panel updateProgressFill = new() { Dock = Forms.DockStyle.Left, BackColor = Teal, Width = 0 };
    private readonly Forms.Label updateProgressText = new WorkspaceLabel() { Name = "updateProgressText", Dock = Forms.DockStyle.Fill, AutoSize = false, ForeColor = SecondaryText, Margin = Forms.Padding.Empty };
    private readonly Forms.Label selectedPeerName = new WorkspaceLabel { AutoSize = true, Font = new Font("Segoe UI", 15, FontStyle.Bold), ForeColor = PrimaryText }.WithText(() => UiText.ManualConnection);
    private readonly Forms.Label selectedPeerAddress = new WorkspaceLabel { AutoSize = true, ForeColor = SecondaryText }.WithText(() => UiText.TargetAddress);
    private readonly Forms.Label discoveryState = new() { AutoSize = true, ForeColor = SecondaryText };
    private readonly List<Peer> discoveredPeers = [];
    private Peer? selectedPeer;
    private string selectedFingerprint = "";
    private bool renderingPeers;

    // Live screen.
    private readonly RemoteScreenView screen = new() { Name = "remoteScreen", Dock = Forms.DockStyle.Fill, SizeMode = Forms.PictureBoxSizeMode.Zoom, BackColor = Color.FromArgb(211, 216, 220) };
    private readonly Forms.Panel screenSurface = new() { Dock = Forms.DockStyle.Fill, BackColor = Color.FromArgb(211, 216, 220), Padding = new Forms.Padding(0) };
    private readonly Forms.Label liveBadge = Badge(() => UiText.Live, "liveBadge");
    private readonly Forms.Label streamOverlay = new Forms.Label { Name = "streamOverlay", AutoSize = true, ForeColor = Color.White, BackColor = Color.FromArgb(190, 20, 38, 48), Padding = new Forms.Padding(10, 7, 10, 7), Visible = true }.WithText(() => UiText.WaitingFreshFrameEllipsis);
    private readonly Forms.Button resumeStreamButton = Button(() => UiText.Get("ConnectionRetryStream"), "resumeStream", 160, primary: true);
    private readonly LocalizedComboBox monitor = new ViewerComboBox { Name = "monitor", DropDownStyle = Forms.ComboBoxStyle.DropDownList, Width = 139 };
    private readonly Forms.CheckBox mouseEnabled = new ViewerCheckBox { Name = "mouseKeyboard", Checked = true, AutoSize = true, ForeColor = PrimaryText }.WithText(() => UiText.MouseKeyboardControl);
    private readonly Forms.CheckBox relayEconomy = new ViewerCheckBox { Name = "relayEconomy", Enabled = false, AutoSize = true, ForeColor = PrimaryText, Location = Point.Empty, Margin = Forms.Padding.Empty }.WithText(() => UiText.RelayEconomy);
    private bool resumeViewingAfterMinimize;
    private readonly RouteStatusLabel streamStatus = new() { Name = "streamStatus", AutoSize = false, Dock = Forms.DockStyle.Fill, Margin = Forms.Padding.Empty, ForeColor = SecondaryText, Font = new Font("Segoe UI", 9.5F), TextAlign = ContentAlignment.MiddleLeft };
    private readonly Forms.Label inputStatus = new() { Name = "inputStatus", AutoSize = false, Dock = Forms.DockStyle.Fill, Margin = Forms.Padding.Empty, ForeColor = SecondaryText, Font = new Font("Segoe UI", 9.5F), TextAlign = ContentAlignment.MiddleRight };
    private readonly RemoteInputState inputState = new();
    private readonly Forms.TextBox remoteText = TextBox("remoteText");
    private readonly Forms.Button typeText = Button(() => UiText.TypeText, "typeText", 112);
    private readonly Forms.Button enterKey = Button(() => UiText.EnterKey, "enterKey", 100);
    private DesktopGeometry? geometry;
    private bool liveFrameFresh;
    private CancellationTokenSource? liveStream;
    private DateTimeOffset? streamStartedUtc;
    private int streamFrames;
    private long streamBytes;
    private string streamCodec = "";

    // Processes and files.
    private readonly RememberedListView processList = new() { Name = "processList", Dock = Forms.DockStyle.Fill, View = Forms.View.Details, FullRowSelect = true, HideSelection = false, MultiSelect = false, BorderStyle = Forms.BorderStyle.None, BackColor = Surface };
    private readonly Forms.Label cpuSummary = SummaryValue("cpuSummary");
    private readonly Forms.Label ramSummary = SummaryValue("ramSummary");
    private readonly Forms.Label processSummary = SummaryValue("processSummary");
    private readonly Forms.Label resourceMeasuredAt = SummaryValue("resourceMeasuredAt");
    private readonly Forms.Label resourceState = new() { Name = "resourceState", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Label volumeSummary = new() { Name = "volumeSummary", AutoSize = false, Dock = Forms.DockStyle.Fill, ForeColor = SecondaryText, Font = new Font("Segoe UI", 9.5F) };
    private SortState<ProcessSortColumn> processSort = new(ProcessSortColumn.CpuPercentTotalMachine, true);
    private readonly List<ProcessSortRow> processRows = [];
    private readonly Forms.TextBox fileDirectory = TextBox("remoteDirectory");
    private readonly Forms.TextBox remotePath = TextBox("remotePath");
    private readonly RememberedListView fileList = new() { Name = "remoteFiles", Dock = Forms.DockStyle.Fill, View = Forms.View.Details, FullRowSelect = true, HideSelection = false, MultiSelect = true, BorderStyle = Forms.BorderStyle.None, BackColor = Surface };
    private readonly Forms.Label fileState = new() { Name = "fileState", AutoSize = true, ForeColor = SecondaryText };
    private SortState<FileSortColumn> fileSort = new(FileSortColumn.Name, false);
    private readonly List<FileSortRow> fileRows = [];
    private string currentDirectory = "";
    private bool fileDirectoryLoaded;
    private Forms.Button openFolderButton = null!;
    private readonly Forms.ProgressBar fileTransferProgress = new() { Name = "fileTransferProgress", Dock = Forms.DockStyle.Top, Height = 12 };
    private readonly Forms.Label fileTransferStatus = new() { Name = "fileTransferStatus", AutoSize = false, Height = 26, ForeColor = PrimaryText };
    private readonly Forms.Label fileTransferDetails = new() { Name = "fileTransferDetails", AutoSize = false, Height = 26, Dock = Forms.DockStyle.Top, ForeColor = SecondaryText };

    // Diagnostics.
    private readonly Forms.ComboBox operations = new() { Name = "operation", DropDownStyle = Forms.ComboBoxStyle.DropDownList, Width = 190 };
    private readonly Forms.NumericUpDown pid = new() { Name = "targetPid", Maximum = int.MaxValue, Width = 90, Minimum = 0 };
    private readonly Forms.TextBox arguments = new() { Name = "arguments", Multiline = true, ScrollBars = Forms.ScrollBars.Vertical, Dock = Forms.DockStyle.Fill, Font = new Font("Consolas", 10), BackColor = Surface, BorderStyle = Forms.BorderStyle.FixedSingle };
    private readonly Forms.TextBox output = new() { Name = "output", Multiline = true, ReadOnly = true, ScrollBars = Forms.ScrollBars.Both, Dock = Forms.DockStyle.Fill, Font = new Font("Consolas", 9), WordWrap = false, BackColor = Surface, BorderStyle = Forms.BorderStyle.FixedSingle };
    private readonly Forms.Label diagnosticState = new() { Name = "diagnosticState", AutoSize = true, ForeColor = SecondaryText };
    private readonly Forms.Label technicalIdentity = new() { Name = "technicalIdentity", AutoSize = true, ForeColor = SecondaryText, MaximumSize = new Size(900, 0) };

    private readonly RemoteInputQueue<QueuedInput> inputQueue = new();
    private readonly string root;
    private readonly bool loopbackOnly;
    private readonly bool startAgentOnLaunch;
    private readonly bool startInTray;
    private readonly bool presenceView;
    private bool adminMaintenanceEnabled;
    private bool changingAdminMaintenance;
    private long nextRoleCheck;
    private string ConnectionPath => Path.Combine(root, "controller.connection");
    private bool movingOrSizing;
    private readonly Forms.Timer renderTimer = new() { Interval = 250 };
    private readonly Forms.Timer inputRecoveryTimer = new() { Interval = 750 };
    private readonly Forms.Timer cursorTimer = new() { Interval = 50 };
    private bool cursorPolling;
    private long nextPhoneInputKeepAlive, phoneInteractionUntil;
    private long? phoneKeepAliveBackoffUntil;
    private readonly Forms.NotifyIcon tray = new();
    private SupportConnectionNotice? connectionNotice;
    private DateTimeOffset? notifiedAgentSession;
    private RemoteClient? client;
    private AgentServer? agent;
    private bool agentNetworkPrepared;
    private CancellationTokenSource? action;
    private CancellationTokenSource? fileTransferLifetime;
    private Forms.Button transferCancelButton = null!;
    private string? inputBlockMessage;
    private CancellationTokenSource? heartbeatLifetime;
    private CancellationTokenSource? discoveryLifetime;
    private CancellationTokenSource? visibleListRefresh;
    private bool discoveryBusy;
    private bool removingComputer;
    private bool RosterBusy => discoveryBusy || removingComputer;
    private CancellationTokenSource? pairingLifetime;
    private CancellationTokenSource? clientUpdateLifetime;
    private Task? heartbeatTask;
    private PowerHold? powerHold;
    private bool heartbeatHealthy;
    private readonly CancellationTokenSource enrollmentLifetime = new();
    private readonly UpdateActivity controllerActivity = new();
    private bool sessionActive;
    private bool supportSession
    {
        get => sessionActive;
        set { sessionActive = value; controllerActivity.Set(value); }
    }
    private bool pairingBusy;
    private bool clientUpdateBusy;
    private bool clientUpToDate;
    private bool synchronizingAgent;
    private bool terminating;
    private bool quitting;
    private bool shutdownStarted;
    private bool suppressTerminationEvent;
    private bool trayVisible;
    private bool shown;
    private readonly DiscoveryRefreshGate discoveryRefreshGate = new();
    private Forms.FormWindowState trayWindowState;
    private bool resumeViewingOnRestore;
    private int operationGeneration;
    private int sessionGeneration;
    private string? operationId;
    private DateTimeOffset? lastMeasurementUtc;

    public string? CurrentPairingCode { get; private set; }
    public AgentServer? Agent => agent;
    public bool AgentNetworkReady => loopbackOnly || agentNetworkPrepared || (PrivateInternet && agent?.RelayConnected == true);
    public RemoteClient? Client => client;

    private readonly string? startupPreparationError;
    private readonly MaintenanceSession agentMaintenance;
    private readonly SettingsDialog settingsDialog;

    public MainForm(bool startAgent = true, string? dataRoot = null, bool loopbackOnly = false, string? startupPreparationError = null, string? languageOverride = null, bool enableSupport = false, bool startInTray = false, bool presenceView = false, bool loadSavedConnection = true)
    {
        // Build the entire 96-DPI layout before WinForms applies startup DPI.
        // Otherwise early layout can consume the scale factor while later
        // panels still contain their unscaled design-time dimensions.
        SuspendLayout();
        Opacity = 0; // Reveal only after the initial layout and native controls have painted.
        root = dataRoot ?? Vault.DefaultRoot;
        computerStore = new(root);
        agentMaintenance = new MaintenanceSession(root);
        diagnostics = new IncidentLog(root);
        this.presenceView = presenceView;
        isUpdateAdmin = !presenceView && new UpdateAdminStore(root).CanControl;
        this.loopbackOnly = loopbackOnly;
        this.startupPreparationError = startupPreparationError;
        startAgentOnLaunch = startAgent && !presenceView;
        this.startInTray = startInTray;
        adminMaintenanceEnabled = !presenceView && (!isUpdateAdmin || AdminMaintenancePreference.Load(root));
        adminMaintenanceToggle.Checked = adminMaintenanceEnabled;
        adminMaintenanceToggle.Enabled = isUpdateAdmin;
        privateSupportEnabled = enableSupport;

        if (startAgentOnLaunch && UnattendedSupport.HasDesktopTransport) StartAgent(refreshUi: false);

        Text = "Remote Debugger " + typeof(MainForm).Assembly.GetName().Version?.ToString(3);
        Name = "RemoteDebuggerMain";
        Icon = LoadApplicationIcon();
        Width = 1280;
        Height = 860;
        MinimumSize = new Size(1060, 720);
        StartPosition = Forms.FormStartPosition.CenterScreen;
        Font = new Font("Segoe UI", 10.5F);
        BackColor = Canvas;
        AutoScaleMode = Forms.AutoScaleMode.Dpi;
        AutoScaleDimensions = new SizeF(96, 96);

        InitializeLanguage(languageOverride);
        settingsDialog = new SettingsDialog(themeSelector, languageSelector);
        BuildShell();
        BuildAgentPage();
        BuildControllerPages();
        BuildTray();
        WireEvents();
        InitializeViewer();
        InitializeFileDrop();
        InitializeWorkspaceState();
        if (!presenceView && loadSavedConnection) LoadSavedConnection();
        InitializeTheme();
        SupportPlatform.ManagedRelaunchRequested += OnManagedRelaunchRequested;

        renderTimer.Tick += (_, _) => { _ = SyncConsoleReceiverAsync(); RefreshUiState(); RefreshDiscoveryIfDue(); ReleaseIdleWorkspace(); };
        Load += (_, _) =>
        {
            RestoreWindowPlacement();
            if (startInTray)
            {
                trayWindowState = WindowState;
                ShowInTaskbar = false;
                WindowState = Forms.FormWindowState.Minimized;
            }
        };
        Shown += MainFormShown;
        if (!presenceView) Shown += (_, _) => { diagnostics.BeginRun(DiagnosticContext()); diagnosticRunStarted = true; };
        FormClosing += MainFormClosing;
        FormClosed += (_, e) =>
        {
            if (e.CloseReason == Forms.CloseReason.WindowsShutDown && agent is { } desktop)
            {
                desktop.Dispose();
                agent = null;
            }
            DisposeResources();
        };
        // Windows sends the same begin/end pair for title-bar moves and border drags.
        ResizeBegin += (_, _) => { movingOrSizing = true; SuspendLayout(); };
        ResizeEnd += (_, _) => { movingOrSizing = false; ResumeLayout(true); };
        Resize += (_, _) => { RefreshIdlePriority(); UpdateMinimizedViewing(); RefreshDiscoveryIfDue(); };
        VisibleChanged += (_, _) => { RefreshIdlePriority(); RefreshDiscoveryIfDue(); };
        ResumeLayout(true);
    }

    private void BuildShell()
    {
        shell.Padding = Forms.Padding.Empty;
        shell.BackColor = Canvas;
        shell.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Absolute, 218));
        shell.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        shell.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 96));
        shell.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100));
        shell.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 48));
        shell.Controls.Add(rail, 0, 0);
        shell.SetRowSpan(rail, 3);
        shell.Controls.Add(header, 1, 0);
        shell.Controls.Add(rolePages, 1, 1);
        shell.Controls.Add(footer, 1, 2);
        Controls.Add(shell);

        BuildRail();
        BuildHeader();
        BuildFooter();
    }

    private void BuildRail()
    {
        var layout = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 1, RowCount = 5, Padding = new Forms.Padding(8, 16, 8, 8), BackColor = Rail };
        layout.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 74));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 104));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 50));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 100));

        var roles = new Forms.FlowLayoutPanel { Dock = Forms.DockStyle.Fill, FlowDirection = Forms.FlowDirection.TopDown, WrapContents = false, Margin = new(8, 0, 8, 0), Padding = new Forms.Padding(0), BackColor = Rail };
        roles.Controls.Add(roleAgent); roles.Controls.Add(roleController);
        foreach (var button in new[] { roleAgent, roleController, navConnection, navScreen, navProcesses, navFiles, navAdvancedTools, navDiagnostics, restartRemote, shutdownRemote }) button.Font = new Font("Segoe UI", 12);
        var brand = new WorkspaceLabel { Name = "appBrand", Text = "Remote\nDebugger", ForeColor = Color.White, Font = new Font("Segoe UI", 15.5f, FontStyle.Bold), Dock = Forms.DockStyle.Fill, Margin = new(0, 0, 0, 3) };
        var brandPanel = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 2, RowCount = 1, Margin = new(8, 0, 8, 0) };
        brandPanel.ColumnStyles.Add(new(Forms.SizeType.Absolute, 59)); brandPanel.ColumnStyles.Add(new(Forms.SizeType.Percent, 100));
        brandPanel.RowStyles.Add(new(Forms.SizeType.Percent, 100));
        var brandIcon = UiGlyph.Icon(UiGlyph.Computer, 42, Color.FromArgb(0, 211, 224)); brandIcon.Margin = new(4, 8, 0, 0);
        brandPanel.Controls.Add(brandIcon, 0, 0); brandPanel.Controls.Add(brand, 1, 0);
        layout.Controls.Add(brandPanel, 0, 0);
        brandPanel.Paint += (_, e) => { using var pen = new Pen(AppTheme.Background(SelectedRail)); e.Graphics.DrawLine(pen, 0, brandPanel.Height - 2, brandPanel.Width, brandPanel.Height - 2); };
        layout.Controls.Add(roles, 0, 1);

        var work = new Forms.FlowLayoutPanel { Name = "workspaceNavigation", Dock = Forms.DockStyle.Fill, FlowDirection = Forms.FlowDirection.TopDown, WrapContents = false, AutoScroll = true, Margin = Forms.Padding.Empty, Padding = new Forms.Padding(0, 6, 0, 0), BackColor = Rail };
        controllerNavCaption.Margin = new(16, 0, 0, 8);
        foreach (var button in new[] { navConnection, navScreen, navProcesses, navFiles, navAdvancedTools, navDiagnostics, restartRemote, shutdownRemote }) { button.Width = 202; button.Height = 45; button.Padding = new(20, 0, 0, 0); button.Margin = new(0, 0, 0, 0); }
        foreach (var button in new[] { navProcesses, navDiagnostics })
        {
            button.Padding = new(46, 0, 0, 0);
            button.Height = 40;
            button.Visible = false;
        }
        ((WorkspaceButton)navAdvancedTools).TrailingGlyph = UiGlyph.Right;
        work.Controls.Add(controllerNavCaption);
        work.Controls.Add(navConnection); work.Controls.Add(navScreen); work.Controls.Add(navFiles);
        work.Controls.Add(navAdvancedTools); work.Controls.Add(navProcesses); work.Controls.Add(navDiagnostics);
        InitializePowerControls(work);
        work.SizeChanged += (_, _) => { foreach (Forms.Control button in work.Controls.OfType<Forms.Button>()) button.Width = work.ClientSize.Width; };
        layout.Controls.Add(work, 0, 2);

        var local = new Forms.Panel { Dock = Forms.DockStyle.Fill, Margin = new(11, 3, 11, 3) };
        var machine = new Forms.Label { Text = Environment.MachineName, AutoSize = false, Width = 138, Height = 23, ForeColor = RailSecondary, Font = new Font("Segoe UI", 11.5F), Location = new Point(42, 17) };
        var version = new Forms.Label { AutoSize = false, Width = 138, Height = 23, ForeColor = RailSecondary, Font = new Font("Segoe UI", 11.5F), Location = new Point(42, isUpdateAdmin ? 67 : 42) }.WithText(() => UiText.DeviceVersion + " " + typeof(MainForm).Assembly.GetName().Version?.ToString(3));
        var settings = RailSubButton(() => UiText.Get("Settings"), "openSettings");
        settings.Dock = Forms.DockStyle.Fill;
        settings.Margin = new(8, 0, 8, 4);
        settings.Click += (_, _) => settingsDialog.ShowModal(this, rail.Width / 3);
        layout.Controls.Add(settings, 0, 3);
        local.Controls.Add(machine);
        var localIcon = UiGlyph.Icon(UiGlyph.Shield, 22, Color.FromArgb(225, 239, 246)); localIcon.Location = new(8, 17); local.Controls.Add(localIcon);
        local.Paint += (_, e) => { using var pen = new Pen(AppTheme.Line(Color.FromArgb(129, 153, 166))); e.Graphics.DrawLine(pen, 8, 0, local.Width - 8, 0); };
        if (isUpdateAdmin)
            local.Controls.Add(new Forms.Label { Name = "adminMode", AutoSize = false, Width = 138, Height = 23, ForeColor = RailSecondary, Font = new Font("Segoe UI", 11.5F), Location = new Point(42, 42) }.WithText(() => UiText.AdminMode));
        local.Controls.Add(version); layout.Controls.Add(local, 0, 4);
        rail.Controls.Add(layout);
        rail.SizeChanged += (_, _) =>
        {
            bool compact = rail.Height < HeaderPixels(760);
            layout.RowStyles[4].Height = HeaderPixels(compact ? 96 : 100);
        };
    }

    private void BuildHeader()
    {
        headerTitle.Font = new Font("Segoe UI", 19.5F, FontStyle.Bold);
        headerTitle.ForeColor = Color.FromArgb(15, 35, 64);
        headerSubtitle.Font = new Font("Segoe UI", 11);
        headerSubtitle.ForeColor = Color.FromArgb(143, 156, 169);
        headerSubtitle.AutoSize = false;
        ((WorkspaceLabel)headerSubtitle).WrapText = false;
        statusDot.Font = new Font("Segoe UI", 9);
        statusLabel.Font = new Font("Segoe UI", 9.5F);
        statusDot.BackColor = statusLabel.BackColor = Color.Transparent;
        statusPill.Controls.Add(statusDot); statusPill.Controls.Add(statusLabel);
        terminateSession.AutoSize = false; terminateSession.MinimumSize = Size.Empty;
        terminateSession.Padding = Forms.Padding.Empty;
        terminateSession.ForeColor = Color.FromArgb(222, 41, 59);
        terminateSession.BackColor = Color.FromArgb(255, 240, 241);
        terminateSession.FlatAppearance.BorderColor = Color.FromArgb(255, 205, 211);
        terminateSession.Visible = false;
        header.Controls.AddRange([headerTitle, headerSubtitle, headerCharts, statusPill, terminateSession]);
        // Compute the parent row on width/state changes, never from a child's Layout event.
        shell.SizeChanged += (_, _) => UpdateHeaderHeight();
        headerCharts.VisibleChanged += (_, _) => { UpdateHeaderHeight(); header.Invalidate(); };
        header.SizeChanged += (_, _) => { LayoutHeader(); header.Invalidate(); };
        headerTitle.TextChanged += (_, _) => LayoutHeader();
        headerTitle.SizeChanged += (_, _) => LayoutHeader();
        statusLabel.TextChanged += (_, _) => LayoutHeader();
        terminateSession.VisibleChanged += (_, _) => LayoutHeader();
        header.Paint += (_, e) =>
        {
            using var pen = new Pen(AppTheme.Line(Divider));
            if (headerCharts.Visible) e.Graphics.DrawLine(pen, 0, HeaderPixels(18), header.Width, HeaderPixels(18));
            e.Graphics.DrawLine(pen, 0, header.Height - 1, header.Width, header.Height - 1);
        };
    }

    private int HeaderPixels(float value) => (int)Math.Round(value * DeviceDpi / 96f);
    private bool HeaderChartsBelow => headerCharts.Visible && shell.ClientSize.Width - shell.ColumnStyles[0].Width < HeaderPixels(1040);
    private bool OnConnectionPage => rolePages.SelectedIndex == 1 && controllerPages.SelectedIndex == 0;

    private void UpdateHeaderHeight()
    {
        shell.RowStyles[0].Height = HeaderPixels(headerCharts.Visible ? HeaderChartsBelow ? 174 : 116 : OnConnectionPage || rolePages.SelectedIndex == 0 ? 100 : 96);
        LayoutHeader();
    }

    private void LayoutHeader()
    {
        if (OnConnectionPage || rolePages.SelectedIndex == 0)
        {
            int inset = HeaderPixels(OnConnectionPage ? 22 : 28);
            if (terminateSession.Font.SizeInPoints != 11.5f) terminateSession.Font = new Font("Segoe UI", 11.5f);
            terminateSession.SetBounds(header.Width - inset - HeaderPixels(128), HeaderPixels(22), HeaderPixels(128), HeaderPixels(44));
            int primaryPillWidth = Math.Max(HeaderPixels(106), statusLabel.PreferredSize.Width + HeaderPixels(32));
            int pillLeft = (terminateSession.Visible ? terminateSession.Left - HeaderPixels(12) : header.Width - inset) - primaryPillWidth;
            statusPill.SetBounds(pillLeft, HeaderPixels(27), primaryPillWidth, HeaderPixels(34));
            statusDot.Location = new(HeaderPixels(12), (statusPill.Height - statusDot.Height) / 2);
            statusLabel.Location = new(HeaderPixels(30), (statusPill.Height - statusLabel.Height) / 2);
            headerTitle.Location = new(inset, HeaderPixels(15));
            headerSubtitle.SetBounds(inset, Math.Min(header.Height - HeaderPixels(34), Math.Max(HeaderPixels(60), headerTitle.Bottom + HeaderPixels(2))), Math.Max(0, (statusPill.Visible ? pillLeft - HeaderPixels(12) : terminateSession.Visible ? terminateSession.Left - HeaderPixels(12) : header.Width - inset) - inset), HeaderPixels(30));
            return;
        }
        int center = HeaderPixels(headerCharts.Visible ? HeaderChartsBelow ? 52 : 66 : 48);
        int left = HeaderPixels(18), gap = HeaderPixels(11);
        int buttonWidth = Math.Max(HeaderPixels(104), terminateSession.PreferredSize.Width);
        terminateSession.SetBounds(header.Width - left - buttonWidth, center - HeaderPixels(19), buttonWidth, HeaderPixels(38));
        int pillWidth = Math.Max(HeaderPixels(106), statusLabel.PreferredSize.Width + HeaderPixels(32));
        int actionsLeft = terminateSession.Visible ? terminateSession.Left - gap - pillWidth : header.Width - left - pillWidth;
        statusPill.SetBounds(actionsLeft, center - HeaderPixels(17), pillWidth, HeaderPixels(34));
        statusDot.Location = new Point(HeaderPixels(12), (statusPill.Height - statusDot.Height) / 2);
        statusLabel.Location = new Point(HeaderPixels(30), (statusPill.Height - statusLabel.Height) / 2);
        headerTitle.Location = new Point(left, center - HeaderPixels(28));
        int titleWidth = Math.Max(HeaderPixels(241), headerTitle.PreferredSize.Width + HeaderPixels(58));
        headerSubtitle.SetBounds(left, Math.Max(center + HeaderPixels(8), headerTitle.Bottom + HeaderPixels(2)), headerCharts.Visible ? titleWidth - left : Math.Max(0, (statusPill.Visible ? actionsLeft : terminateSession.Visible ? terminateSession.Left : header.Width) - left - gap), HeaderPixels(24));
        int chartLeft = HeaderChartsBelow ? left : titleWidth;
        int chartRight = HeaderChartsBelow ? header.Width - left : actionsLeft - HeaderPixels(10);
        headerCharts.SetBounds(chartLeft, HeaderPixels(HeaderChartsBelow ? 96 : 34), Math.Max(0, chartRight - chartLeft), HeaderPixels(66));
    }

    private void BuildFooter()
    {
        var line = new Forms.Panel { Dock = Forms.DockStyle.Top, Height = 1, BackColor = Divider }; footer.Controls.Add(line);
        footerContent.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 58)); footerContent.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 42));
        footerLeft.Margin = Forms.Padding.Empty; footerRight.Margin = Forms.Padding.Empty;
        SetScreenFooter(false);
        footer.Controls.Add(footerContent);
        connectionFooterIcon.Location = new(28, 14); connectionFooterIcon.Visible = false; footer.Controls.Add(connectionFooterIcon); connectionFooterIcon.BringToFront();
    }

    private void SetScreenFooter(bool visible)
    {
        Forms.Control left = visible && !selectingSignInField ? streamStatus : footerLeft;
        Forms.Control right = visible ? selectingSignInField ? streamStatus : inputStatus : footerRight;
        if (footerContent.GetControlFromPosition(0, 0) == left && footerContent.GetControlFromPosition(1, 0) == right) return;
        footerContent.Controls.Clear();
        footerContent.Controls.Add(left, 0, 0);
        footerContent.Controls.Add(right, 1, 0);
    }

    private void BuildControllerPages()
    {
        var page = new PagePanel(() => UiText.TakeControl) { BackColor = Canvas };
        page.Controls.Add(controllerPages);
        controllerPages.TabPages.Add(BuildConnectionPage());
        controllerPages.TabPages.Add(BuildScreenPage());
        controllerPages.TabPages.Add(BuildProcessPage());
        controllerPages.TabPages.Add(BuildFilePage());
        controllerPages.TabPages.Add(BuildDiagnosticsPage());
        rolePages.TabPages.Add(page);
    }

    private static string UpdateProgressDescription(AgentUpdateProgress progress) => progress.Stage switch
    {
        "preparing" => UiText.PreparingUpdate,
        "hashing" => UiText.PreparingUpdatePackage,
        "finalizing" => UiText.FinalizingUpdate,
        "transferring" => UiText.Format(UiText.TransferProgress, progress.TransferPercent, progress.TransferredBytes / 1048576d, progress.TotalBytes / 1048576d),
        "verifying" => UiText.TransferVerifying,
        "restarting" => UiText.TransferRestarting,
        "complete" => UiText.VersionSynchronized,
        _ => UiText.PreparingTransfer
    };

    private void ShowUpdateProgress(AgentUpdateProgress progress)
    {
        updateProgressArea.Visible = true;
        if (connectedUpdateProgress == null || progress.Stage == "idle")
            connectedUpdateProgress = CreateUpdateProgress(client?.Connection.Fingerprint ?? "connected");
        connectedUpdateReport = progress;
        connectedUpdateProgress.Report(progress.Stage == "idle" ? "preparing" : progress.Stage, progress.TransferredBytes, progress.TotalBytes);
        updateProgressFill.BackColor = Teal;
        updateProgressText.ForeColor = PrimaryText;
        RefreshUpdateProgress();
        if (progress.Stage == "complete") SaveUpdateTimings();
    }

    private PagePanel BuildScreenPage()
    {
        var page = new PagePanel(() => UiText.RemoteScreen) { BackColor = Canvas, Padding = Forms.Padding.Empty };
        monitor.Items.Add(new MonitorChoice(0, () => UiText.PrimaryMonitor)); monitor.SelectedIndex = 0;
        economyHost.Controls.Add(relayEconomy);
        var top = new Forms.TableLayoutPanel { Name = "viewerToolbar", Dock = Forms.DockStyle.Top, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
            MinimumSize = new Size(0, 52), ColumnCount = 4, RowCount = 1, Padding = new Forms.Padding(18, 0, 18, 0), Margin = Forms.Padding.Empty, BackColor = Color.FromArgb(247, 249, 251) };
        top.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        top.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        top.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
        top.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
        top.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.AutoSize));
        var toolbar = new Forms.FlowLayoutPanel { Dock = Forms.DockStyle.Fill, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
            WrapContents = true, Padding = new Forms.Padding(0, 8, 0, 8), Margin = Forms.Padding.Empty };
        Forms.Control[] toolbarControls = [RowLabel(() => UiText.Monitor, "monitorLabel"), monitor, mouseEnabled, shareClipboard, economyHost];
        for (int i = 0; i < toolbarControls.Length; i++)
        {
            toolbarControls[i].Anchor = Forms.AnchorStyles.Left;
            toolbarControls[i].ForeColor = Color.FromArgb(30, 49, 80);
            toolbarControls[i].Margin = new Forms.Padding(0, 0, i switch { 0 => 14, 1 or 2 => 24, 3 => 26, _ => 0 }, 0);
            toolbar.Controls.Add(toolbarControls[i]);
        }
        chatToggle.Anchor = secureAttention.Anchor = fullScreenButton.Anchor = Forms.AnchorStyles.Right;
        chatToggle.Margin = secureAttention.Margin = new Forms.Padding(0, 8, 8, 8); fullScreenButton.Margin = new Forms.Padding(0, 8, 0, 8);
        top.Controls.Add(toolbar, 0, 0); top.Controls.Add(chatToggle, 1, 0);
        top.Controls.Add(secureAttention, 2, 0); top.Controls.Add(fullScreenButton, 3, 0);
        top.SizeChanged += (_, _) =>
        {
            int space = top.Width - HeaderPixels(18) - toolbarControls.Sum(c => c.Width + c.Margin.Horizontal)
                - chatToggle.Width - secureAttention.Width - fullScreenButton.Width - HeaderPixels(16);
            int inset = Math.Clamp(space, HeaderPixels(18), HeaderPixels(146));
            if (top.Padding.Right != inset) top.Padding = new Forms.Padding(HeaderPixels(18), 0, inset, 0);
        };
        toolbarControls[0].ForeColor = Color.FromArgb(91, 105, 121);
        relayEconomy.ForeColor = Color.FromArgb(30, 49, 80);
        resumeStreamButton.Visible = false;
        screenSurface.Controls.AddRange([screen, liveBadge, streamOverlay, resumeStreamButton, chatPanel]);
        InitializeChat();
        liveBadge.BringToFront(); streamOverlay.BringToFront(); resumeStreamButton.BringToFront(); liveBadge.Location = new Point(16, 14);
        screen.Resize += CenterStreamOverlay;
        streamOverlay.SizeChanged += CenterStreamOverlay;
        resumeStreamButton.SizeChanged += CenterStreamOverlay;
        resumeStreamButton.VisibleChanged += CenterStreamOverlay;
        var view = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 1, RowCount = 1, Padding = Forms.Padding.Empty, Margin = Forms.Padding.Empty };
        screenSurface.Margin = Forms.Padding.Empty;
        // An automatic column can grow to the bitmap's preferred width when DPI
        // changes. Keep the viewer inside the workspace.
        view.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        view.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100)); view.Controls.Add(screenSurface, 0, 0);
        shareClipboard.CheckedChanged += (_, _) => { SaveViewerPreferences(); RefreshClipboardSharing(); };
        page.Controls.Add(view); page.Controls.Add(top); return page;
    }

    private PagePanel BuildProcessPage()
    {
        var page = new PagePanel(() => UiText.Processes) { BackColor = Canvas, Padding = new Forms.Padding(28) };
        refreshResourcesButton = Button(() => UiText.Refresh, "refreshResources", 100, primary: true);
        var action = ControlRow(refreshResourcesButton, resourceState);
        var summary = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Top, AutoSize = true, ColumnCount = 4, RowCount = 1, Margin = Forms.Padding.Empty, Padding = new Forms.Padding(0, 16, 0, 10) };
        summary.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        for (int i = 0; i < 4; i++) summary.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 25));
        AddSummary(summary, 0, () => "CPU", cpuSummary); AddSummary(summary, 1, () => "RAM", ramSummary); AddSummary(summary, 2, () => UiText.Processes, processSummary); AddSummary(summary, 3, () => UiText.MeasuredAt, resourceMeasuredAt);
        processList.Columns.Add("PID", 80, Forms.HorizontalAlignment.Right); processList.Columns.Add("", 240).WithText(() => UiText.Application); processList.Columns.Add("CPU %", 100, Forms.HorizontalAlignment.Right); processList.Columns.Add("", 110, Forms.HorizontalAlignment.Right).WithText(() => UiText.RamMib); processList.Columns.Add("", 100).WithText(() => UiText.Responding); processList.Columns.Add("", 300).WithText(() => UiText.Window);
        processList.RememberLayout(root, "pid", "name", "cpu", "ram", "responding", "window");
        var layout = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 1, RowCount = 4, Margin = Forms.Padding.Empty };
        layout.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100));
        volumeSummary.AutoSize = true; volumeSummary.AutoEllipsis = false; volumeSummary.Margin = new Forms.Padding(0, 0, 0, 12);
        layout.Controls.Add(action, 0, 0); layout.Controls.Add(summary, 0, 1); layout.Controls.Add(volumeSummary, 0, 2); layout.Controls.Add(processList, 0, 3); page.Controls.Add(layout); return page;
    }

    private PagePanel BuildFilePage()
    {
        var page = new PagePanel(() => UiText.Files) { BackColor = Canvas, Padding = new Forms.Padding(28) };
        fileDirectory.ReadOnly = false; fileDirectory.PlaceholderText = UiText.RemoteFolderPlaceholder;
        uploadButton = Button(() => UiText.UploadFile, "upload", 150, primary: true); var parent = parentFolderButton = Button(() => UiText.ParentFolder, "parentFolder", 78); var refresh = browseFilesButton = Button(() => UiText.Refresh, "browseFiles", 92);
        openFolderButton = Button(() => UiText.OpenRemoteFolder, "openRemoteFolder", 64);
        var pathRow = ControlRow(fileDirectory, openFolderButton, parent, refresh);
        pathRow.ColumnStyles[0] = new Forms.ColumnStyle(Forms.SizeType.Percent, 100); fileDirectory.Anchor |= Forms.AnchorStyles.Right;
        remotePath.ReadOnly = true; remotePath.PlaceholderText = UiText.SelectFileInList;
        var selectionRow = ControlRow(RowLabel(() => UiText.SelectedFile, "selectionLabel"), remotePath);
        selectionRow.ColumnStyles[1] = new Forms.ColumnStyle(Forms.SizeType.Percent, 100); remotePath.Anchor |= Forms.AnchorStyles.Right;
        uploadFolderButton = Button(() => UiText.UploadFolder, "uploadFolder", 160); downloadButton = Button(() => UiText.Download, "download", 102);
        transferCancelButton = Button(() => UiText.Cancel, "cancelTransfer", 100); transferCancelButton.Enabled = false;
        transferCancelButton.Click += (_, _) => fileTransferLifetime?.Cancel();
        var fileButtons = ControlRow(uploadButton, uploadFolderButton, downloadButton);
        var transferHeader = ControlRow(fileTransferStatus, transferCancelButton);
        transferHeader.ColumnStyles[0] = new Forms.ColumnStyle(Forms.SizeType.Percent, 100); fileTransferStatus.Anchor |= Forms.AnchorStyles.Right;
        fileTransferStatus.SetText(() => UiText.FileTransfers); fileTransferDetails.SetText(() => UiText.FileTransferReady);
        var transferArea = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Top, AutoSize = true, ColumnCount = 1, RowCount = 3, Margin = new Forms.Padding(0, 12, 0, 0) };
        transferArea.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        for (int i = 0; i < 3; i++) transferArea.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        transferArea.Controls.Add(transferHeader, 0, 0); transferArea.Controls.Add(fileTransferProgress, 0, 1); transferArea.Controls.Add(fileTransferDetails, 0, 2);
        fileList.Columns.Add("", 330).WithText(() => UiText.Name); fileList.Columns.Add("", 100).WithText(() => UiText.FileType); fileList.Columns.Add("", 105, Forms.HorizontalAlignment.Right).WithText(() => UiText.Size); fileList.Columns.Add("", 220).WithText(() => UiText.Modified);
        fileList.RememberLayout(root, "name", "type", "size", "modified");
        var layout = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 1, RowCount = 7, Margin = Forms.Padding.Empty };
        layout.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        for (int i = 0; i < 5; i++) layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        fileState.Margin = new Forms.Padding(0, 4, 0, 12); fileState.Dock = Forms.DockStyle.Top;
        layout.Controls.Add(RowLabel(() => UiText.RemoteFolder, "remoteFolderLabel"), 0, 0); layout.Controls.Add(pathRow, 0, 1); layout.Controls.Add(fileButtons, 0, 2);
        layout.Controls.Add(selectionRow, 0, 3); layout.Controls.Add(fileState, 0, 4); layout.Controls.Add(fileList, 0, 5); layout.Controls.Add(transferArea, 0, 6); page.Controls.Add(layout);
        parent.Click += async (_, _) => await OpenRemoteFolderAsync(ParentPath(currentDirectory));
        refresh.Click += async (_, _) => await BrowseFilesAsync();
        openFolderButton.Click += async (_, _) => await OpenRemoteFolderAsync(fileDirectory.Text.Trim().Trim('"'));
        fileDirectory.KeyDown += async (_, e) => { if (e.KeyCode == Forms.Keys.Enter) { e.SuppressKeyPress = true; await OpenRemoteFolderAsync(fileDirectory.Text.Trim().Trim('"')); } };
        fileDirectory.TextChanged += (_, _) => RefreshControllerControls();
        return page;
    }

    private PagePanel BuildDiagnosticsPage()
    {
        var page = new PagePanel(() => UiText.Diagnostics) { BackColor = Canvas, Padding = new Forms.Padding(28) };
        executeButton = Button(() => UiText.Execute, "execute", 92, primary: true); cancelButton = Button(() => UiText.Cancel, "cancel", 82);
        var top = ControlRow(RowLabel(() => UiText.Action, "operationLabel"), operations, RowLabel("PID", "pidLabel"), pid, executeButton, cancelButton);
        technicalIdentity.AutoSize = false; technicalIdentity.Dock = Forms.DockStyle.Fill; technicalIdentity.TextAlign = ContentAlignment.MiddleLeft;
        diagnosticState.AutoSize = false; diagnosticState.Dock = Forms.DockStyle.Fill; diagnosticState.TextAlign = ContentAlignment.MiddleLeft; diagnosticState.Margin = Forms.Padding.Empty;
        operations.Items.AddRange(Templates.Keys.Cast<object>().ToArray()); operations.SelectedIndex = 0;
        var layout = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Fill, ColumnCount = 1, RowCount = 6, Margin = Forms.Padding.Empty };
        layout.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 32)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 148)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 32));
        layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Absolute, 12)); layout.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.Percent, 100));
        layout.Controls.Add(technicalIdentity, 0, 0); layout.Controls.Add(top, 0, 1);
        layout.Controls.Add(DiagnosticSection(() => UiText.JsonArguments, "argumentsLabel", arguments, () => UiText.AdjustArguments), 0, 2);
        layout.Controls.Add(diagnosticState, 0, 3); layout.Controls.Add(new Forms.Panel(), 0, 4);
        layout.Controls.Add(DiagnosticSection(() => UiText.Result, "resultLabel", output), 0, 5); page.Controls.Add(layout); return page;
    }

    private void BuildTray()
    {
        tray.Icon = Icon; tray.Visible = true;
        var menu = new Forms.ContextMenuStrip();
        menu.Items.Add("", null, (_, _) => ShowWorkspace()).WithText(() => UiText.Open);
        if (presenceView)
        {
            tray.Text = "Remote Debugger — " + UiText.GiveReady;
            tray.MouseClick += (_, e) => { if (e.Button == Forms.MouseButtons.Left) ShowWorkspace(); };
        }
        else
        {
            menu.Items.Add("", null, async (_, _) => await TerminateSupportAsync()).WithText(() => UiText.EndSupport);
            menu.Items.Add(new Forms.ToolStripSeparator());
            menu.Items.Add("", null, (_, _) => { NativeStandby.QuitTray(); RequestQuit(); }).WithText(() => UiText.Quit);
            tray.DoubleClick += (_, _) => ShowWorkspace();
        }
        tray.ContextMenuStrip = menu;
        AppTheme.ConfigureMenu(menu);
    }

    private void WireEvents()
    {
        roleAgent.Click += (_, _) => SelectRole(0);
        roleController.Click += async (_, _) => { SelectRole(1); await ResumeSavedSupportAsync(); RefreshDiscoveryIfDue(); };
        navConnection.Click += (_, _) => SelectControllerPage(0); navScreen.Click += (_, _) => SelectControllerPage(1); navProcesses.Click += (_, _) => SelectControllerPage(2); navFiles.Click += (_, _) => SelectControllerPage(3); navDiagnostics.Click += (_, _) => SelectControllerPage(4);
        navAdvancedTools.Click += (_, _) =>
        {
            advancedToolsExpanded = !advancedToolsExpanded;
            RefreshAdvancedTools(rolePages.SelectedIndex == 1);
            UpdateHeader();
        };
        terminateSession.Click += async (_, _) => await TerminateSupportAsync();
        copyAgentCode.Click += (_, _) => { if (!string.IsNullOrWhiteSpace(CurrentPairingCode)) Forms.Clipboard.SetText(CurrentPairingCode); SetFooterMessage(() => UiText.CodeCopied); RefreshFooter(); };
        preparePlatform.Click += async (_, _) => await ProvisionPlatformAsync();
        enableSupport.Click += async (_, _) => await EnablePrivateSupportAsync();
        adminMaintenanceToggle.CheckedChanged += async (_, _) => await ApplyAdminMaintenancePreferenceAsync();
        discoverButton.Click += async (_, _) => await DiscoverAsync(true);
        rolePages.SelectedIndexChanged += (_, _) => FocusDeviceList();
        controllerPages.SelectedIndexChanged += (_, _) => FocusDeviceList();
        peers.SelectedIndexChanged += (_, _) => SelectPeerFromList();
        peers.ItemActivate += (_, _) =>
        {
            if (peers.SelectedItems.Count == 1 && peers.SelectedItems[0].Tag is Peer { HasEndpoint: true } peer && peer == selectedPeer)
                pairButton.PerformClick();
        };
        host.TextChanged += (_, _) =>
        {
            if (selectedPeer?.Host == host.Text.Trim()) return;
            selectedPeer = null; selectedFingerprint = "";
            selectedPeerName.SetText(() => UiText.EnterPc); selectedPeerAddress.SetText(() => UiText.IdentityBoundToCode);
            RefreshConnectionDetails();
        };
        code.KeyPress += (_, e) => { if (!char.IsControl(e.KeyChar) && !char.IsAsciiDigit(e.KeyChar)) e.Handled = true; };
        code.KeyDown += async (_, e) => { if (e.KeyCode == Forms.Keys.Enter) { e.SuppressKeyPress = true; await PairSelectedAsync(); } };
        pairButton.Click += async (_, _) => await PairSelectedAsync();
        updateClientButton.Click += async (_, _) => await UpdateConnectedClientAsync();
        resumeStreamButton.Click += (_, _) => { if (CanResumeStream) _ = StartStreamAsync(); };
        relayEconomy.CheckedChanged += (_, _) =>
        {
            if (updatingEconomy) return;
            economyPreferred = relayEconomy.Checked;
            SaveViewerPreferences();
            if (liveStream != null) { StopStream(() => UiText.ViewingSuspended); _ = StartStreamAsync(); }
        };
        monitor.SelectedIndexChanged += (_, _) => { if (!refreshingMonitorLabels && liveStream != null) { StopStream(() => UiText.MonitorChanged); _ = StartStreamAsync(); } };
        mouseEnabled.CheckedChanged += (_, _) => { SaveViewerPreferences(); inputState.Enabled = mouseEnabled.Checked; if (!mouseEnabled.Checked) ReleaseHeldInputForCurrentSession(); RefreshInputStatus(); };
        restartAgent.Click += (_, _) => { agent?.Dispose(); agent = null; agentIdle = false; StartAgent(); _ = PrepareAgentAsync(); };
        Deactivate += (_, _) => { ReleaseHeldInputForCurrentSession(); RefreshInputStatus(); };
        Activated += (_, _) => RefreshInputStatus();
        inputRecoveryTimer.Tick += (_, _) => RetryInputRecovery();
        cursorTimer.Tick += async (_, _) => await RefreshSharedCursorAsync();
        screen.MouseDown += (_, e) => { screen.Focus(); RefreshInputStatus(); var applied = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously); QueueMouse("down", e, applied); BeginViewerFileGesture(e, applied.Task); };
        screen.MouseUp += (_, e) => { QueueMouse("up", e); viewerDragOrigin = null; viewerDragCandidate = null; };
        screen.MouseMove += async (_, e) =>
        {
            if (client?.Connection.IsAndroid == true && e.Button == Forms.MouseButtons.None)
            {
                // Wake the existing WAN link while aiming, without sending a touch.
                if (client is { ScreenRoute: "Direct WAN", ActiveRoute: "Direct WAN" } && CanSendInput())
                {
                    long now = Environment.TickCount64;
                    if (now >= phoneInteractionUntil) nextPhoneInputKeepAlive = now;
                    phoneInteractionUntil = now + 2_000;
                }
                return;
            }
            if (await ContinueViewerFileGestureAsync(e) || !screen.ShouldForwardMouseMove(e.Location, Environment.TickCount64)) return;
            QueueMouse("move", e);
        };
        screen.MouseLeave += (_, _) => { screen.ResetMouseMove(); if (client?.Connection.IsAndroid != true && geometry != null && Forms.Control.MouseButtons == Forms.MouseButtons.None) QueueInput(new { kind = "pointerLeave", layoutId = geometry.LayoutId }); };
        screen.MouseWheel += (_, e) => QueueMouse("wheel", e); screen.GotFocus += (_, _) => RefreshInputStatus(); screen.LostFocus += (_, _) => { ReleaseHeldInputForCurrentSession(); RefreshInputStatus(); };
        typeText.Click += (_, _) => QueueFocusedText(); enterKey.Click += (_, _) => { if (!CanSendFocusedInput()) return; QueueInput(new { kind = "keyDown", virtualKey = 13 }); QueueInput(new { kind = "keyUp", virtualKey = 13 }); };
        processList.ColumnClick += (_, e) => { processSort = processSort.Toggle(ProcessColumn(e.Column)); RenderProcesses(); }; processList.SelectedIndexChanged += (_, _) => { if (processList.SelectedItems.Count > 0 && processList.SelectedItems[0].Tag is ProcessSortRow row) { pid.Value = row.Pid; } };
        fileList.ColumnClick += (_, e) => { fileSort = fileSort.Toggle(FileColumn(e.Column)); RenderFiles(); };
        fileList.SelectedIndexChanged += (_, _) =>
        {
            int count = fileList.SelectedItems.Count;
            if (count > 1) remotePath.SetText(() => UiText.Format(UiText.ItemCount, count));
            else remotePath.SetText(count == 1 && fileList.SelectedItems[0].Tag is FileSortRow row ? row.Path : "");
            RefreshControllerControls();
        };
        fileList.DoubleClick += async (_, _) => { if (fileList.SelectedItems.Count == 1 && fileList.SelectedItems[0].Tag is FileSortRow { IsDirectory: true } row) await OpenRemoteFolderAsync(row.Path); };
        refreshResourcesButton.Click += async (_, _) => await RefreshResourcesAsync(); executeButton.Click += async (_, _) => await ExecuteSelectedAsync(); cancelButton.Click += async (_, _) => await CancelActionAsync(); uploadButton.Click += async (_, _) => await UploadFileAsync(); uploadFolderButton.Click += async (_, _) => await UploadFolderAsync(); downloadButton.Click += async (_, _) => await DownloadFileAsync();
    }

    // These named controls are created in page builders to keep event wiring readable.
    private Forms.Button refreshResourcesButton = null!;
    private Forms.Button executeButton = null!;
    private Forms.Button cancelButton = null!;
    private Forms.Button uploadButton = null!;
    private Forms.Button uploadFolderButton = null!;
    private Forms.Button downloadButton = null!;

    private void LoadSavedConnection()
    {
        // Keep the protected connection profile available for an authenticated
        // resume after a controller restart. Discovery still selects the online
        // computer for a new private-internet session when this resume is absent.
        try
        {
            var saved = RemoteClient.Load(ConnectionPath);
            if (managedRoster ? !fleet.ContainsKey(saved.Connection.Fingerprint) : computerStore.IsRemoved(saved.Connection.Fingerprint)) return;
            client = saved;
            client.RouteFailed = RecordRouteFailure;
            if (!PrivateInternet)
            {
                host.SetText(client.Connection.Host);
                // Reuse the address as a convenience. A new displayed code starts
                // a new PAKE exchange that authenticates the current certificate;
                // an old saved pin must not block fresh pairing after reinstall.
                selectedFingerprint = "";
                selectedPeerName.SetText(() => UiText.SavedConnection);
                selectedPeerAddress.SetText(client.Connection.Host);
            }
        }
        catch { client = null; }
    }

    private async void MainFormShown(object? sender, EventArgs e)
    {
        if (startInTray)
        {
            trayVisible = true;
            Hide();
        }
        // The service owns the listener. This window only presents its verified idle state.
        if (presenceView)
        {
            roleController.Enabled = false;
            SelectRole(0);
            RefreshUiState();
            Opacity = 1;
            return;
        }
        renderTimer.Start();
        _ = PumpInputAsync();
        if (RequestedPanel is { } panel)
        {
            await ShowTrialPanelAsync(panel);
            return;
        }
        if (AttendedRestartTarget is { } machine)
        {
            shown = true; Opacity = 1; await OpenAttendedRestartAsync(machine); return;
        }
        if (!startInTray && File.Exists(new SecurityMigrationStore(root).PendingSetupPath)) ShowSecuritySetup();
        // A protected relay profile is already the user's authorization to keep
        // this managed computer available. Re-enable its listener on every
        // normal launch without requiring a second button click.
        privateSupportEnabled = WindowLifetime.EnableSupportAtStartup(
            PrivateInternet, HasConfiguredPrivateSupport(), privateSupportEnabled);
        int initialRole = isUpdateAdmin ? 1 : 0;
        roleController.Enabled = isUpdateAdmin;
        SelectRole(initialRole);
        if (agent?.UsesDesktopTransport == true) _ = PrepareAgentAsync();
        if (initialRole == 1)
        {
            if (agent == null && startAgentOnLaunch && (!PrivateInternet || privateSupportEnabled)) { StartAgent(); _ = PrepareAgentAsync(); }
            if (client != null && !NativeStandby.LocalRequest) _ = ResumeSavedSupportAsync();
        }
        shown = true;
        if (!loopbackOnly) _ = Task.Run(() => UpdaterEnrollment.StartAsync(root, enrollmentLifetime.Token));
        ScheduleDirectUpdates();
        RefreshDiscoveryIfDue();
        await Task.Yield();
        if (!IsDisposed) { Refresh(); Opacity = 1; }
    }

    private async Task ResumeSavedSupportAsync()
    {
        if (!new UpdateAdminStore(root).CanControl) return;
        RemoteClient? target = client;
        if (target == null || supportSession || pairingBusy || quitting || terminating) return;
        int generation = ++operationGeneration;
        sessionGeneration++;
        var resumeCts = new CancellationTokenSource();
        pairingLifetime = resumeCts;
        pairingBusy = true;
        synchronizingAgent = false;
        UpdateHeader(); RefreshControllerControls(); RefreshFooter();
        var resumeFocus = ActiveControl;
        try
        {
            JsonElement heartbeat = await target.HeartbeatAsync(resumeCts.Token);
            target.ObserveDesktopHeartbeat(heartbeat);
            bool connected = heartbeat.TryGetProperty("session", out var session) &&
                session.TryGetProperty("connected", out var connectedValue) && connectedValue.GetBoolean();
            if (generation != operationGeneration || !ReferenceEquals(target, client) || !connected) return;
            await target.PreferDirectAtSessionStartAsync(resumeCts.Token);
            if (generation != operationGeneration || !ReferenceEquals(target, client)) return;
            clientUpToDate = RemoteClient.BinaryMatched(heartbeat);
            if (!RemoteClient.CompatibleTarget(target.Connection, heartbeat))
            {
                if (RemoteClient.RequiresLegacyUpdate(heartbeat))
                {
                    await TerminateControllerSessionAsync();
                    connectionState.SetText(() => UiText.UpdateAvailable);
                }
                return;
            }
            updateProgressArea.Visible = false; supportSession = true; heartbeatHealthy = false; powerHold ??= PowerHold.Acquire();
            SelectRole(1); SelectControllerPage(1); code.SetText("");
            connectionState.SetText(() => UiText.SessionEstablished); SetFooterMessage(() => UiText.SessionEstablished); SetFooterDetail(() => UiText.LoadingMeasurements); RefreshFooter();
            StartHeartbeat(); _ = LoadInitialRemoteStateAsync(generation);
        }
        catch (RemoteOperationException ex) when (ex.Code == "device_shutting_down")
        {
            if (generation == operationGeneration) await EndRemoteSupportAsync(target, ex.Code);
        }
        catch (Exception ex)
        {
            _ = await TryRetainFailedSynchronizationAsync(target, generation);
            if (generation == operationGeneration && ReferenceEquals(target, client))
            {
                ShowSynchronizationFailure(ConnectionFailureText(ex), ex); RefreshFooter();
            }
        }
        finally
        {
            bool ownsResume = ReferenceEquals(pairingLifetime, resumeCts);
            if (ownsResume)
            {
                if (updateProgressArea.Visible && !supportSession)
                {
                    updateProgressText.SetText(() => UiText.SynchronizationInterrupted);
                    updateProgressText.ForeColor = DestructiveText; updateProgressFill.BackColor = DestructiveText;
                }
                pairingLifetime = null;
                synchronizingAgent = false;
                resumeCts.Dispose();
            }
            if (ownsResume || generation == operationGeneration)
            {
                pairingBusy = false;
                UpdateHeader(); RefreshControllerControls(); RefreshFooter();
                if (ActiveControl == resumeFocus) FocusDeviceList();
                RefreshDiscoveryIfDue();
            }
        }
    }

    private void RefreshDiscoveryIfDue()
    {
        if (!shown || AttendedRestartTarget != null) return;
        bool visible = OnConnectionPage && Visible && WindowState != Forms.FormWindowState.Minimized && !trayVisible;
        long now = Environment.TickCount64;
        bool ready = isUpdateAdmin && discoverButton.Enabled && !quitting && !RosterBusy;
        if (discoveryRefreshGate.ShouldRefresh(visible, ready, now))
            _ = DiscoverAsync(true);
    }

    private void OnManagedRelaunchRequested()
    {
        PostUi(() =>
        {
            if (quitting) return;
            quitting = true;
            shutdownStarted = true;
            _ = ShutdownAndCloseAsync();
        });
    }

    private async Task ShutdownAndCloseAsync()
    {
        if (await ShutdownAsync())
        {
            if (!IsDisposed) Close();
        }
        else
        {
            quitting = false;
            shutdownStarted = false;
        }
    }

    public void StartAgent() => StartAgent(refreshUi: true);

    private void StartAgent(bool refreshUi)
    {
        if (agent != null || consolePaused || machineReceiver) return;
        try
        {
            receiverSession = RegisteredReceiverSession();
            if (receiverSession > 0 && InteractiveProcessLauncher.ActiveConsoleSessionId != receiverSession && !InstallingUpdate)
            {
                consolePaused = true;
                return;
            }
            // Pairing can appear immediately without triggering the broad Windows
            // firewall consent dialog. LAN listening starts only after the
            // provisioned broker has verified the Private/LocalSubnet rules.
            agentIdle = false;
            var started = new AgentServer(root, loopbackOnly: loopbackOnly || !agentNetworkPrepared, enableInternet: !loopbackOnly,
                enableAdminMaintenance: adminMaintenanceEnabled, maintenance: agentMaintenance);
            agent = started;
            localReceiverFingerprint = started.Fingerprint;
            WindowsSharingScope = started.WindowsSharingScope;
            allUsers.Checked = WindowsSharing.Enabled(WindowsSharingScope);
            started.Status += text => PostUi(() => { if (ReferenceEquals(agent, started)) { RefreshIdlePriority(); agentLog.SetText(text); RefreshFooter(); } });
            started.TerminationRequested += reason =>
            {
                if (suppressTerminationEvent || quitting) return;
                PostUi(() =>
                {
                    if (!ReferenceEquals(agent, started)) return;
                    if (WindowLifetime.ExitAfterAgentStop(reason)) { agent = null; RequestQuit(); }
                    else if (WindowLifetime.RestartAfterAgentStop(reason)) _ = RestartAgentAfterSupportEndAsync(started);
                });
            };
            agent.Start();
            agentFingerprint.SetText(agent.Fingerprint);
            SetFooterDetail(() => UiText.CloseToTray);
            if (refreshUi) RefreshUiState();
        }
        catch (Exception ex)
        {
            if (receiverSession > 0 && ex is System.Net.Sockets.SocketException { SocketErrorCode: System.Net.Sockets.SocketError.AddressAlreadyInUse })
                consolePaused = true; // Retry via the broker if the prior receiver still holds the port.
            agent?.Dispose(); agent = null; agentState.SetText(() => UiText.PreparationFailedPrefix + ex.Message); SetFooterMessage(() => UiText.AgentUnavailable);
            if (refreshUi) RefreshFooter();
        }
    }

    public void StopAgent()
    {
        pairingLifetime?.Cancel();
        InvalidateInputSession();
        _ = StopAgentAsync();
    }

    private async Task<bool> StopAgentAsync()
    {
        AgentServer? local = agent;
        if (local == null) return true;
        suppressTerminationEvent = true;
        try { await local.TerminateAsync(CancellationToken.None); }
        catch (Exception ex) { SetFooterMessage(() => UiText.AgentStopIncomplete); footerDetail = ex.Message; RefreshFooter(); return false; }
        finally { suppressTerminationEvent = false; }
        local.Dispose();
        agentMaintenance.SetEnabled(false);
        if (ReferenceEquals(agent, local)) agent = null;
        privateSupportEnabled = PrivateInternet && HasConfiguredPrivateSupport();
        powerHold?.Dispose(); powerHold = null; CurrentPairingCode = null; RefreshUiState();
        return true;
    }

    private async Task RestartAgentAfterSupportEndAsync(AgentServer ended)
    {
        if (quitting || consolePaused || !ReferenceEquals(agent, ended)) return;
        // A terminated AgentServer deliberately keeps its listener in a
        // revoked state. Dispose that instance before starting a fresh one so
        // a new pairing grant/code is created and the relay becomes reachable
        // again without user interaction.
        if (ended.UsesDesktopTransport && !ended.IsServiceDesktop) await UnattendedSupport.ReleaseDesktopAsync();
        if (quitting || consolePaused || !ReferenceEquals(agent, ended)) return;
        agent = null;
        agentIdle = false;
        CurrentPairingCode = null;
        try { ended.Dispose(); } catch { }
        powerHold?.Dispose(); powerHold = null;
        if (PrivateInternet)
            privateSupportEnabled = HasConfiguredPrivateSupport();
        if (PrivateInternet && !privateSupportEnabled) { RefreshUiState(); return; }
        if (ended.IsServiceDesktop)
        {
            consolePaused = true;
            await SyncConsoleReceiverAsync();
            return;
        }
        StartAgent();
        await PrepareAgentAsync();
    }

    private async Task PrepareAgentAsync()
    {
        AgentServer? preparing = agent;
        if (preparing == null) return;
        if (loopbackOnly) { agentNetworkState.SetText(() => UiText.LocalOnly); return; }
        try
        {
            SupportPlatformStatus status = await SupportPlatform.PrepareAsync(requireFirewall: !loopbackOnly);
            if (!ReferenceEquals(agent, preparing) || quitting || consolePaused) return;
            if (status.Available && status.FirewallReady && !agentNetworkPrepared)
            {
                // Keep the displayed code, rate limits and any accepted local
                // connection while widening the prepared listener to the LAN.
                preparing.EnablePrivateNetwork();
                agentNetworkPrepared = true;
            }
            ApplyPlatformStatus(status);
            if (status.Available && status.FirewallReady && !preparing.UsesDesktopTransport)
            {
                await UnattendedSupport.ConfigureAsync(root, preparing.SupportEnabled);
                // The first enrollment started in the tray before a service profile existed.
                // Yield its listener before the service claims the private port and relay.
                if (ReferenceEquals(agent, preparing) && !quitting && !preparing.Paired && preparing.SupportEnabled &&
                    !InstallingUpdate && HasConfiguredPrivateSupport() && (receiverSession = RegisteredReceiverSession()) > 0)
                {
                    preparing.Dispose();
                    agent = null;
                    consolePaused = true;
                    nextConsoleRetry = Environment.TickCount64 + 1000;
                }
            }
            if (startupPreparationError != null)
                ShowSetupNotice(() => UiText.InstalledStartupFailedPrefix + startupPreparationError);
        }
        catch (Exception ex) { ShowSetupNotice(() => UiText.AutomaticPreparationFailedPrefix + ex.Message); }
    }

    private async Task ProvisionPlatformAsync()
    {
        preparePlatform.Enabled = false;
        try { ApplyPlatformStatus(await SupportPlatform.ProvisionAsync()); if (!quitting) await PrepareAgentAsync(); }
        catch (Exception ex) { ShowSetupNotice(() => UiText.ActivationFailedPrefix + ex.Message); }
        finally { preparePlatform.Enabled = true; }
    }

    private void ApplyPlatformStatus(SupportPlatformStatus status)
    {
        serviceSetupRequired = status.RequiresAdministratorConsent && SupportPlatform.RequiresAdministratorProvisioning(status);
        agentNetworkState.SetText(() => status.FirewallReady ? UiText.Ready : status.RequiresAdministratorConsent ? UiText.ActivationRequired : UiText.Unavailable);
        agentNetworkState.ForeColor = status.FirewallReady ? ConnectedText : WarningText;
        agentSleepState.SetText(() => powerHold != null ? UiText.Suspended : UiText.Get("GiveSleepAllowed"));
        agentSleepState.ForeColor = powerHold != null ? PrimaryText : SecondaryText;
        if (PrivateInternet) HideSetupNotice();
        else if (status.RequiresAdministratorConsent) ShowSetupNotice(() => UiText.EnableSupportNotice);
        else if (status.Available || status.Provisioned) HideSetupNotice();
        output.SetText(Pretty(status));
        SetFooterMessage(() => status.FirewallReady ? UiText.ReadyForConnection : UiText.EnablePrivateNetwork); RefreshFooter();
    }

    private async Task ApplyAdminMaintenancePreferenceAsync()
    {
        if (changingAdminMaintenance || !isUpdateAdmin) return;
        bool requested = adminMaintenanceToggle.Checked;
        bool previous = adminMaintenanceEnabled;
        if (requested == previous) return;

        changingAdminMaintenance = true;
        adminMaintenanceToggle.Enabled = false;
        try
        {
            AdminMaintenancePreference.Save(root, requested);
            adminMaintenanceEnabled = requested;
            if (agent is { } current && !agentIdle)
                await current.SetAdminMaintenanceEnabledAsync(requested);
            if (!loopbackOnly) await UnattendedSupport.ConfigureAsync(root, requested);
            SetFooterMessage(() => requested ? UiText.AdminMaintenanceEnabledMessage : UiText.AdminMaintenanceDisabledMessage);
            SetFooterDetail(() => UiText.CloseToTrayShort);
        }
        catch (Exception ex)
        {
            // Failure must never restore permission after the user switched it off.
            adminMaintenanceEnabled = requested && previous;
            try { AdminMaintenancePreference.Save(root, adminMaintenanceEnabled); } catch { }
            if (agent != null) try { await agent.SetAdminMaintenanceEnabledAsync(adminMaintenanceEnabled); } catch { }
            adminMaintenanceToggle.Checked = adminMaintenanceEnabled;
            SetFooterMessage(() => UiText.AdminMaintenanceChangeFailedPrefix);
            footerDetail = ex.Message;
        }
        finally
        {
            changingAdminMaintenance = false;
            adminMaintenanceToggle.Enabled = isUpdateAdmin;
            RefreshUiState();
            RefreshFooter();
        }
    }

    private void ShowSetupNotice(Func<string> message)
    {
        setupNoticeText.SetText(() => string.IsNullOrWhiteSpace(message()) ? UiText.WindowsPermissionOnce : message());
        setupNotice.Visible = true;
    }

    private void HideSetupNotice() => setupNotice.Visible = false;

    private bool idlePriority;
    private void RefreshIdlePriority()
    {
        bool idle = (trayVisible || WindowState == Forms.FormWindowState.Minimized) &&
            !supportSession && !pairingBusy && agent?.Paired != true && !quitting;
        if (idle == idlePriority || IsDisposed) return;
        idlePriority = idle;
        renderTimer.Interval = idle ? 500 : 250;
        try
        {
            using var self = Process.GetCurrentProcess();
            if (self.PriorityClass == (idle ? ProcessPriorityClass.Normal : ProcessPriorityClass.BelowNormal))
                self.PriorityClass = idle ? ProcessPriorityClass.BelowNormal : ProcessPriorityClass.Normal;
        }
        catch (System.ComponentModel.Win32Exception ex) { Trace.WriteLine(ex.Message); }
    }

    private UpdateAdminStore? roleObserver;
    private void RefreshUiState()
    {
        if (IsDisposed) return;
        RefreshIdlePriority();
        if (presenceView)
        {
            UpdateAgentState(); UpdatePrivateAgentState(); UpdateAgentPresentation(); UpdateHeader(); RefreshFooter();
            return;
        }
        if (!changingAdminMaintenance && Environment.TickCount64 >= nextRoleCheck)
        {
            nextRoleCheck = Environment.TickCount64 + 500;
            bool wasUpdateAdmin = isUpdateAdmin;
            roleObserver ??= new UpdateAdminStore(root);
            if (roleObserver.RoleRefreshDue(Environment.TickCount64, supportSession || pairingBusy || agent?.Paired == true))
                isUpdateAdmin = roleObserver.CanControl;
            if (wasUpdateAdmin != isUpdateAdmin)
            {
                if (!isUpdateAdmin)
                {
                    directUpdateLifetime?.Cancel();
                    privateSupportEnabled = HasConfiguredPrivateSupport();
                    if (supportSession || pairingBusy) _ = TerminateControllerSessionAsync(remoteSessionEnded: true);
                }
                ScheduleDirectUpdates();
            }
            roleController.Enabled = isUpdateAdmin && !terminating;
            changingAdminMaintenance = true;
            adminMaintenanceEnabled = agent?.SupportEnabled ?? (!isUpdateAdmin || AdminMaintenancePreference.Load(root));
            adminMaintenanceToggle.Checked = adminMaintenanceEnabled;
            adminMaintenanceToggle.Enabled = isUpdateAdmin && !terminating;
            changingAdminMaintenance = false;
            if (!isUpdateAdmin && rolePages.SelectedIndex == 1) SelectRole(0);
        }
        RefreshClipboardSharing();
        SampleDiagnostics();
        RefreshPowerHold();
        UpdateSupportConnectionNotice();
        if (movingOrSizing || !Visible || WindowState == Forms.FormWindowState.Minimized) return;
        UpdateAgentState(); if (PrivateInternet) UpdatePrivateAgentState(); UpdateInternetState(); UpdateAgentPresentation(); UpdateHeader(); RefreshControllerControls(); RefreshFooter(); RefreshInputStatus();
        if (fleetRefreshing || fleet.Values.Any(device => NeedsFleetProgressAnimation(device.State))) peers.Invalidate();
        if (updateProgressArea.Visible && updateProgressFill.BackColor == AppTheme.Background(Teal)) RefreshUpdateProgress();
        if (!agentIdle && agent?.Operations.Maintenance is { } maintenance)
        {
            var state = Json.Element(maintenance.Status); bool active = state.TryGetProperty("active", out var a) && a.GetBoolean(); bool brokerAvailable = !state.TryGetProperty("brokerAvailable", out var broker) || broker.GetBoolean(); bool requiresProvisioning = state.TryGetProperty("requiresProvisioning", out var provisioning) && provisioning.GetBoolean(); bool paired = agent?.Session.HasPaired == true;
            if (!adminMaintenanceEnabled || !maintenance.Enabled)
            {
                agentMaintenanceState.SetText(() => UiText.AdminMaintenanceDisabled);
                agentMaintenanceState.ForeColor = SecondaryText;
            }
            else
            {
                bool inputReady = state.TryGetProperty("inputReady", out var input) && input.GetBoolean();
                agentMaintenanceState.SetText(() => active ? paired ? UiText.Active : inputReady ? UiText.Ready : UiText.Preparing : !paired ? UiText.AfterConnection : requiresProvisioning ? UiText.ActivationRequired : !brokerAvailable ? UiText.Unavailable : UiText.Preparing);
                agentMaintenanceState.ForeColor = active ? ConnectedText : !paired ? SecondaryText : requiresProvisioning || !brokerAvailable ? WarningText : SecondaryText;
            }
        }
    }

    private void UpdateAgentState()
    {
        if (agent is { SupportEnabled: false })
        {
            agentHeading.SetText(() => UiText.AdminMaintenanceDisabled);
            agentSubtitle.SetText(() => UiText.AdminMaintenanceDisabledMessage);
            agentState.SetText(() => UiText.NoActiveConnection);
            agentSessionNote.SetText(() => UiText.PcNoLongerAccessible);
            agentPairCode.SetText(""); CurrentPairingCode = null;
            copyAgentCode.Visible = pairingCountdown.Visible = restartAgent.Visible = false;
            pairingCountdownText.SetText("");
            agentNetworkState.SetText(() => UiText.AdminMaintenanceDisabled);
            return;
        }
        var transfer = agent?.Session.Connected == true ? agent.Operations.FileTransfer : null;
        bool updateOngoing = agent != null && !agentIdle && IsOngoingUpdate(agent.UpdateProgress);
        pairingCountdown.Visible = !PrivateInternet || !agentIdle && (updateOngoing || transfer != null);
        pairingCountdown.Height = updateOngoing || transfer != null ? 12 : 4;
        pairingCountdown.Style = transfer?.Stage == "preparing" && !updateOngoing ? Forms.ProgressBarStyle.Marquee : Forms.ProgressBarStyle.Continuous;
        pairingCountdown.AccessibleName = updateOngoing ? UiText.ClientUpdateProgress : transfer != null ? UiText.FileTransfers : UiText.PairingCodeCaption;
        agentSleepState.SetText(() => powerHold != null ? UiText.Suspended : UiText.Get("GiveSleepAllowed"));
        agentSleepState.ForeColor = powerHold != null ? PrimaryText : SecondaryText;
        bool paired = agent?.Session.HasPaired == true;
        if (PrivateInternet && agent != null && !agentIdle && !paired && !updateOngoing) return;
        copyAgentCode.Visible = !PrivateInternet && !paired && !agentIdle;
        restartAgent.Visible = !PrivateInternet && agentIdle;
        float stateFontSize = paired ? 24 : 42;
        if (agentPairCode.Font.Size != stateFontSize)
        {
            var previousFont = agentPairCode.Font;
            agentPairCode.Font = new Font(paired ? "Segoe UI" : "Consolas", stateFontSize, FontStyle.Bold);
            previousFont.Dispose();
        }
        if (agent == null || agentIdle)
        {
            CurrentPairingCode = null;
            pairingCountdown.Value = 0; pairingCountdownText.SetText("");
            agentMaintenanceState.SetText(() => adminMaintenanceEnabled ? UiText.Inactive : UiText.AdminMaintenanceDisabled);
            setupNotice.Visible = false;
            // UpdatePrivateAgentState supplies the idle text. Changing wrapping twice moves the support button.
            if (PrivateInternet && !paired) return;
            agentPairCode.SetText(agentIdle ? "" : "— — —");
            agentHeading.SetText(() => agentIdle ? UiText.SupportEnded : UiText.ShareCode);
            agentSubtitle.SetText(() => agentIdle ? UiText.PcNoLongerAccessible : UiText.EnterCodeOnController);
            agentEyebrow.SetText(() => agentIdle ? UiText.SessionClosedCaption : UiText.PairingCodeCaption);
            agentState.SetText(() => agentIdle ? UiText.NoActiveConnection : UiText.AgentAwaitingPreparation);
            agentSessionNote.SetText(() => agentIdle ? UiText.RevokedAccessNote : UiText.PreparingSupport);
            agentNetworkState.SetText(() => agentIdle ? UiText.Waiting : UiText.Preparing);
            return;
        }
        agentEyebrow.SetText(() => paired ? UiText.SupportSessionCaption : UiText.PairingCodeCaption);
        agentHeading.SetText(() => agent?.Session.State == "reconnecting" ? UiText.ConnectionInterruptedHeading : paired ? UiText.PcBeingAssisted : UiText.ShareCode);
        agentSubtitle.SetText(() => paired ? UiText.ConnectionStaysVisible : internetConfigured && !loopbackOnly ? UiText.InternetInstructions : UiText.EnterCodeOnController);
        var session = agent.Session;
        var updateProgress = agent.UpdateProgress;
        if (paired && !terminating && !quitting)
            if (session.State is "connected" or "updating" or "reconnecting")
                SetFooterMessage(() => session.State switch { "connected" => UiText.SupportActive, "updating" => UiText.AgentSynchronizing, _ => UiText.WaitingForController });
        if (!agentIdle && IsOngoingUpdate(updateProgress))
        {
            CurrentPairingCode = null;
            pairingCountdown.Value = updateProgress.TransferPercent * 3;
            pairingCountdownText.SetText(() => UpdateProgressDescription(updateProgress));
            agentPairCode.SetText(() => UiText.Synchronizing);
            agentState.SetText(() => UiText.SessionPreparingAgent);
            agentSessionNote.SetText(() => UiText.CommandsDisabledUntilVersions);
            return;
        }
        if (session.Connected && session.Ready)
        {
            CurrentPairingCode = null; pairingCountdownText.SetText(() => UiText.CodeConsumed); if (transfer == null) pairingCountdown.Value = 0; string duration = session.StartedUtc is { } started ? FormatDuration(DateTimeOffset.UtcNow - started) : UiText.JustNow; agentPairCode.SetText(() => UiText.ControllerConnected); agentState.SetText(() => UiText.Format(UiText.ConnectedDuration, duration)); agentSessionNote.SetText(() => UiText.AuthenticatedControllerNote);
            if (transfer != null)
            {
                var metrics = FileTransferMetrics.Calculate(transfer.TransferredBytes, transfer.TotalBytes, transfer.BytesThisAttempt, transfer.Elapsed);
                pairingCountdown.Value = metrics.Percent * 3;
                agentState.SetText(() => UiText.Format(transfer.Receiving ? UiText.ReceivingFile : UiText.SendingFile, Path.GetFileName(transfer.Path)));
                pairingCountdownText.SetText(() => transfer.Stage switch
                {
                    "preparing" => UiText.PreparingFileTransfer,
                    "verifying" => UiText.VerifyingFileTransfer,
                    "complete" => transfer.Receiving ? UiText.FileReceived : UiText.FileSent,
                    "paused" => UiText.TransferPaused,
                    "failed" => transfer.Error ?? UiText.CannotReadFolder,
                    _ => UiText.Format(UiText.FileTransferNumbers, metrics.Percent, FormatBytes(transfer.TransferredBytes), FormatBytes(transfer.TotalBytes),
                        metrics.BytesPerSecond > 0 ? FormatBytes((long)metrics.BytesPerSecond) + "/s" : "—",
                        metrics.Remaining is { } eta ? FormatTransferEta(eta) : UiText.CalculatingTransferEta)
                });
            }
        }
        else if (session.Connected)
        {
            CurrentPairingCode = null; pairingCountdown.Value = updateProgress.TransferPercent * 3; pairingCountdownText.SetText(() => UpdateProgressDescription(updateProgress)); agentPairCode.SetText(() => UiText.Synchronizing); agentState.SetText(() => UiText.SessionPreparingAgent); agentSessionNote.SetText(() => UiText.CommandsDisabledUntilVersions);
        }
        else if (session.HasPaired && session.State == "reconnecting")
        {
            agentPairCode.SetText(() => UiText.SessionInterrupted); CurrentPairingCode = null; var remaining = session.DisconnectDeadlineUtc is { } d ? d - DateTimeOffset.UtcNow : TimeSpan.Zero; pairingCountdownText.SetText(() => remaining > TimeSpan.Zero ? UiText.Format(UiText.ReconnectionCountdown, remaining) : UiText.WaitingForReconnection); pairingCountdown.Value = 0; agentState.SetText(() => UiText.WaitingForReconnection); agentSessionNote.SetText(() => UiText.ReconnectionGraceNote);
        }
        else
        {
            string current = agent.Pairing.CurrentCode ?? ""; CurrentPairingCode = current.Length == 6 ? current : null; agentPairCode.SetText(FormatPairingCode(current)); var expires = agent.Pairing.ExpiresUtc; var remaining = expires - DateTimeOffset.UtcNow; int seconds = Math.Clamp((int)Math.Ceiling(remaining.TotalSeconds), 0, 300); pairingCountdown.Value = seconds; pairingCountdownText.SetText(() => seconds > 0 ? UiText.Format(UiText.NewCodeCountdown, TimeSpan.FromSeconds(seconds)) : UiText.PreparingNextCode); agentState.SetText(() => UiText.WaitingForConnection); agentSessionNote.SetText(() => UiText.CodeRotatesNote);
        }
    }

    private void UpdateHeader()
    {
        bool onAgent = rolePages.SelectedIndex == 0;
        bool onController = !onAgent;
        if (onAgent)
        {
            headerTitle.SetText(() => UiText.GiveControl); headerSubtitle.SetText(() => UiText.Get("GiveControlSubtitle"));
        }
        else
        {
            var presentation = ControllerPagePresentation(controllerPages.SelectedIndex);
            headerTitle.SetText(presentation.Title);
            if (controllerPages.SelectedIndex == 0)
                headerSubtitle.SetText(() => UiText.Get("ConnectionInstructions"));
            else if (PrivateInternet && selectedPeer != null)
                headerSubtitle.SetText(selectedPeer.Name);
            else if (supportSession && client != null)
                headerSubtitle.SetText(() => selectedPeer == null || selectedPeer.Name == client.Connection.Host
                    ? client.Connection.Host + UiText.SupportSessionSuffix
                    : selectedPeer.Name + " · " + client.Connection.Host);
            else if (selectedPeer != null)
                headerSubtitle.SetText(selectedPeer.Name + " · " + selectedPeer.Host);
            else
                headerSubtitle.SetText(PrivateInternet && controllerPages.SelectedIndex == 0 ? UiText.PrivateConnectInstructions : presentation.Subtitle);
        }

        bool updateOngoing = onAgent && agent != null && IsOngoingUpdate(agent.UpdateProgress);
        bool connected = onAgent ? agent?.Session is { Connected: true, Ready: true } && !updateOngoing : heartbeatHealthy && supportSession && !clientUpdateBusy;
        bool reconnecting = onAgent ? agent?.Session.State == "reconnecting" : supportSession && !heartbeatHealthy && !clientUpdateBusy;
        bool pairing = onController && pairingBusy && !synchronizingAgent;
        bool synchronizing = onAgent && (agent?.Session is { Connected: true, Ready: false } || updateOngoing) ||
            onController && ((pairingBusy && synchronizingAgent) || clientUpdateBusy);
        AppTheme.SetColors(statusPill, connected ? ConnectedBack : reconnecting ? Color.FromArgb(255, 244, 222) : Color.FromArgb(237, 241, 244));
        AppTheme.SetColors(statusDot, foreground: connected ? Color.FromArgb(50, 137, 91) : reconnecting ? WarningText : SecondaryText);
        AppTheme.SetColors(statusLabel, foreground: connected ? ConnectedText : reconnecting ? WarningText : Color.FromArgb(80, 103, 113));
        statusLabel.SetText(() => connected ? UiText.Connected : reconnecting ? UiText.Reconnecting : synchronizing ? UiText.SynchronizingEllipsis : pairing ? UiText.Pairing : agentIdle && onAgent ? UiText.SessionClosed : UiText.Waiting);
        statusPill.AccessibleName = statusLabel.Text;
        statusPill.Visible = onAgent ? connected || reconnecting || synchronizing : controllerPages.SelectedIndex != 0;
        bool showTerminateSession = ShouldShowTerminateSession(onAgent, agentIdle, agent?.Session.Connected == true,
            agent?.Session.State, supportSession, synchronizingAgent);
        if (terminateSession.Visible != showTerminateSession) terminateSession.Visible = showTerminateSession;
        float titleSize = OnConnectionPage || onAgent ? 24 : 19.5f, subtitleSize = OnConnectionPage || onAgent ? 13.5f : 11;
        if (headerTitle.Font.SizeInPoints != titleSize) headerTitle.Font = new Font("Segoe UI", titleSize, FontStyle.Bold);
        if (headerSubtitle.Font.SizeInPoints != subtitleSize) headerSubtitle.Font = new Font("Segoe UI", subtitleSize);
        AppTheme.SetColors(headerTitle, foreground: OnConnectionPage || onAgent ? PrimaryText : Color.FromArgb(15, 35, 64));
        AppTheme.SetColors(headerSubtitle, foreground: OnConnectionPage || onAgent ? SecondaryText : Color.FromArgb(143, 156, 169));
        UpdateHeaderHeight();
        static void SelectButton(Forms.Button button, bool selected)
        {
            ((WorkspaceButton)button).Selected = selected;
            AppTheme.SetColors(button, selected ? SelectedRail : Rail);
        }
        SelectButton(roleController, onController);
        SelectButton(roleAgent, onAgent);
        if (roleAgent.Parent is Forms.FlowLayoutPanel roles)
        {
            roles.Margin = onAgent ? new(0, HeaderPixels(2), 0, 0) : new(HeaderPixels(8), 0, HeaderPixels(8), 0);
            foreach (var button in new[] { roleAgent, roleController })
            {
                button.Width = roles.ClientSize.Width; button.Height = HeaderPixels(onAgent ? 46 : 42);
                button.Padding = new(HeaderPixels(onAgent ? 20 : 12), 0, 0, 0);
            }
        }
        SelectButton(navConnection, onController && controllerPages.SelectedIndex == 0);
        SelectButton(navScreen, onController && controllerPages.SelectedIndex == 1);
        SelectButton(navProcesses, onController && controllerPages.SelectedIndex == 2);
        SelectButton(navFiles, onController && controllerPages.SelectedIndex == 3);
        SelectButton(navDiagnostics, onController && controllerPages.SelectedIndex == 4);
        SelectButton(navAdvancedTools, onController && !advancedToolsExpanded && (controllerPages.SelectedIndex is 2 or 4));
    }

    private void RefreshFooter()
    {
        connectionFooterIcon.Visible = (OnConnectionPage || rolePages.SelectedIndex == 0) && PrivateInternet;
        footerLeft.Padding = new(connectionFooterIcon.Visible ? 36 : 0, 0, 0, 0);
        bool screenFooter = rolePages.SelectedIndex == 1 && !terminating && controllerPages.SelectedIndex == 1;
        SetScreenFooter(screenFooter);
        if (rolePages.SelectedIndex == 0 && PrivateInternet && !agentIdle && !terminating)
        {
            footerLeft.SetText(() => UiText.Get("ConnectionPrivateNetwork")); footerRight.SetText(() => UiText.CloseToTray); return;
        }
        if (rolePages.SelectedIndex != 1 || terminating) { footerLeft.SetText(footerMessage); footerRight.SetText(footerDetail); return; }
        if (screenFooter)
        {
            if (selectingSignInField && restartSignInInstruction is { } instruction) footerLeft.SetText(instruction);
            return;
        }
        if (controllerPages.SelectedIndex == 0 && PrivateInternet) { footerLeft.SetText(() => UiText.Get("ConnectionPrivateNetwork")); footerRight.SetText(() => UiText.CloseToTray); return; }
        var text = WorkspacePresentation.Footer(controllerPages.SelectedIndex, connectionState.Text, streamStatus.Text,
            resourceState.Text, fileState.Text, diagnosticState.Text, PrivateInternet ? selectedPeer?.Name ?? "" : host.Text,
            lastMeasurementUtc is { } measured ? UiText.Format(UiText.ProcessMeasurement, processRows.Count, measured.ToLocalTime()) : UiText.NoMeasurement,
            currentDirectory, operations.SelectedItem?.ToString() ?? "");
        footerLeft.SetText(() => clientUpdateBusy ? UiText.Synchronizing : supportSession && !heartbeatHealthy ? UiText.ReconnectionInProgress : text.Status);
        footerRight.SetText(PrivateInternet && controllerPages.SelectedIndex == 0 && selectedPeer == null ? "" : text.Detail);
    }

    private void SelectRole(int index)
    {
        if (index == 1 && !new UpdateAdminStore(root).CanControl) index = 0;
        // Role navigation is presentation-only. Keep a local agent and a remote
        // controller session alive independently when the user changes views.
        bool roleChanged = index != rolePages.SelectedIndex;
        bool preserveSessions = ShouldPreserveActiveSessionsOnRoleSwitch(rolePages.SelectedIndex, index,
            agent != null, supportSession || pairingBusy);
        if (roleChanged)
        {
            pairingLifetime?.Cancel();
            if (preserveSessions && rolePages.SelectedIndex == 1 && liveStream != null)
                StopStream(() => UiText.ViewingSuspended);
            InvalidateInputSession();
        }
        rolePages.SelectedIndex = index;
        controllerNavCaption.Visible = index == 1; navConnection.Visible = index == 1; navScreen.Visible = index == 1; navFiles.Visible = index == 1;
        RefreshAdvancedTools(index == 1);
        if (index == 0 && RequestedPanel == null && agent == null && !quitting && !agentIdle && (!PrivateInternet || privateSupportEnabled)) { StartAgent(); _ = PrepareAgentAsync(); }
        if (index == 1 && !supportSession)
        {
            SetFooterMessage(() => UiText.ChoosePc);
            SetFooterDetail(() => UiText.CloseToTrayShort);
            RefreshFooter();
        }
        if (index == 1 && supportSession && client != null && liveStream == null && controllerPages.SelectedIndex == 1)
            _ = StartStreamAsync();
        UpdateHeader();
    }

    internal static bool ShouldShowConnectionNotice(SupportSessionSnapshot? session, DateTimeOffset? notifiedSession,
        bool updateOngoing) => session is { Connected: true, Ready: true, StartedUtc: { } started }
            && started != notifiedSession && !updateOngoing;

    private void UpdateSupportConnectionNotice()
    {
        var session = agent?.Session;
        bool updateOngoing = agent != null && IsOngoingUpdate(agent.UpdateProgress);
        if (session is not { Connected: true, Ready: true } || updateOngoing || agentIdle || terminating || quitting)
        {
            connectionNotice?.Close();
            return;
        }
        if (!ShouldShowConnectionNotice(session, notifiedAgentSession, updateOngoing)) return;
        connectionNotice?.Close();
        var notice = new SupportConnectionNotice();
        notice.FormClosed += (_, _) => { if (ReferenceEquals(connectionNotice, notice)) connectionNotice = null; };
        notice.ViewSessionRequested += (_, _) => { if (trayVisible) RestoreFromTray(); SelectRole(0); Activate(); };
        notice.EndSupportRequested += async (_, _) => await TerminateAgentSessionAsync();
        notice.Show();
        connectionNotice = notice;
        notifiedAgentSession = session.StartedUtc;
    }

    private void RefreshAdvancedTools(bool onController)
    {
        navAdvancedTools.Visible = onController;
        navProcesses.Visible = navDiagnostics.Visible = onController && advancedToolsExpanded;
        ((WorkspaceButton)navAdvancedTools).TrailingGlyph = advancedToolsExpanded ? UiGlyph.Down : UiGlyph.Right;
        navAdvancedTools.Invalidate();
    }

    private void SelectControllerPage(int index)
    {
        index = AvailableControllerPage(index, supportSession, terminating);
        if (index is 2 or 4)
        {
            advancedToolsExpanded = true;
            RefreshAdvancedTools(rolePages.SelectedIndex == 1);
        }
        if (liveStream != null && controllerPages.SelectedIndex == 1 && index != 1) StopStream(() => UiText.ViewingSuspended);
        controllerPages.SelectedIndex = index; UpdateHeader(); RefreshControllerControls(); RefreshFooter();
        if (index == 1 && supportSession && client != null && liveStream == null) _ = StartStreamAsync();
        if (index == 2) { RenderProcesses(); if (processRows.Count == 0 && supportSession && heartbeatHealthy) _ = RefreshResourcesAsync(); }
        if (index == 3 && fileRows.Count == 0 && supportSession && heartbeatHealthy) _ = BrowseFilesAsync();
    }

    private async Task DiscoverAsync(bool explicitRefresh)
    {
        if (!new UpdateAdminStore(root).CanControl) return;
        if (RosterBusy || pairingBusy || supportSession || FleetBusy || fleetRefreshing || rolePages.SelectedIndex != 1 || quitting) return;
        discoveryBusy = true;
        discoveryLifetime?.Dispose(); discoveryLifetime = new CancellationTokenSource();
        // The heartbeat's sign-out check and local CLI discovery have separate lifetimes.
        if (explicitRefresh && NativeStandby.Installed) visibleListRefresh = discoveryLifetime;
        var ct = discoveryLifetime.Token;
        try
        {
            discoveryRefreshGate.RefreshStarted(Environment.TickCount64);
            discoveryState.SetText(() => explicitRefresh ? UiText.SearchingPcs : UiText.SearchingAtStartup); discoverButton.Enabled = false;
            var inspections = explicitRefresh && managedRoster ? new Dictionary<string, JsonElement>(StringComparer.OrdinalIgnoreCase) : null;
            var result = await FindDevicesAsync(2500, ct, inspections);
            ct.ThrowIfCancellationRequested();
            if (pairingBusy || supportSession || FleetBusy || fleetRefreshing || rolePages.SelectedIndex != 1 || quitting || IsDisposed || !isUpdateAdmin) return;
            if (result.Members != null) ApplyRoster(result.Members, save: false);
            if (PrivateInternet && fleet.Values.Any(d => d.Online && !d.Peer.IsAndroid && PeerDiscovery.Rebind(d.Peer, result.Peers) == null))
                discoveryRefreshGate.WindowsPeerLost(Environment.TickCount64);
            discoveredPeers.Clear();
            discoveredPeers.AddRange(result.Peers.OrderBy(p => p.Name, StringComparer.CurrentCultureIgnoreCase));
            ObserveFleet(); SaveFleet();
            if (selectedPeer != null) selectedPeer = PeerDiscovery.Rebind(selectedPeer, discoveredPeers) ?? selectedPeer;
            if (selectedPeer != null)
            {
                selectedFingerprint = selectedPeer.Fingerprint; host.SetText(selectedPeer.Host); selectedPeerName.SetText(DeviceDisplayName(selectedPeer));
                if (PrivateInternet) connectionState.SetText(SelectedConnectionHint);
            }
            else if (PrivateInternet || string.IsNullOrWhiteSpace(host.Text))
            {
                if (computerStore.SelectedFingerprint is { } saved && fleet.TryGetValue(saved, out var previous))
                    SelectPeer(previous.Peer);
                else if (computerStore.SelectedFingerprint == null && discoveredPeers.Count == 1)
                    SelectPeer(discoveredPeers[0]);
                else ClearComputerSelection();
            }
            RenderPeers();
            discoveryState.SetText(() => result.UsedLanFallback
                ? discoveredPeers.Count > 0 ? UiText.Format(UiText.LanFallbackActive, discoveredPeers.Count) : UiText.InternetUnavailable
                : PrivateInternet && fleet.Count > 0 ? ""
                : discoveredPeers.Count == 0
                    ? PrivateInternet ? UiText.NoInternetPcs : UiText.NoPcsFound
                    : UiText.Format(UiText.AvailablePcCount, discoveredPeers.Count));
            await RefreshFleetVersionsAsync(ct, inspections: inspections);
        }
        catch (Exception ex) when (ex is OperationCanceledException || ct.IsCancellationRequested) { }
        catch (Exception ex)
        {
            if (PrivateInternet)
            {
                foreach (var key in fleet.Keys.ToArray()) fleet[key] = fleet[key] with { Online = false, State = "offline", Detail = "" };
                RenderPeers();
            }
            discoveryState.SetText(() => UiText.SearchUnavailablePrefix + ConnectionFailureText(ex));
        }
        finally
        {
            visibleListRefresh = null;
            discoveryBusy = false;
            if (!IsDisposed) { RefreshControllerControls(); ScheduleDirectUpdates(); }
        }
    }

    private bool IsRemotePeer(Peer peer)
    {
        var localAddresses = System.Net.NetworkInformation.NetworkInterface.GetAllNetworkInterfaces()
            .SelectMany(adapter => adapter.GetIPProperties().UnicastAddresses)
            .Select(unicast => unicast.Address);
        return PeerDiscoveryPolicy.IsRemoteAddress(peer.Host, localAddresses);
    }

    private void RenderPeers()
    {
        string keep = selectedPeer == null ? host.Text.Trim() : DeviceKey(selectedPeer);
        renderingPeers = true;
        peers.BeginUpdate();
        try
        {
            peers.Items.Clear();
            foreach (var peer in fleet.Values.OrderBy(d => d.Peer.Name, StringComparer.CurrentCultureIgnoreCase).Select(d => d.Peer))
            {
                var item = new Forms.ListViewItem(DeviceDisplayName(peer));
                if (!PrivateInternet) item.SubItems.Add(peer.Host);
                if (PrivateInternet && fleet.TryGetValue(DeviceKey(peer), out var device))
                {
                    item.SubItems.Add(device.Version.Length == 0 ? "—" : device.Version);
                    item.SubItems.Add(FleetState(device)); item.SubItems.Add(device.Detail);
                }
                else item.SubItems.Add(fleet.TryGetValue(DeviceKey(peer), out var known) && !known.Online ? UiText.DeviceOffline : UiText.Available);
                item.Tag = peer; peers.Items.Add(item);
                if (keep.Length > 0 && StringComparer.OrdinalIgnoreCase.Equals(selectedPeer == null ? peer.Host : DeviceKey(peer), keep))
                    item.Selected = true;
            }
        }
        finally
        {
            peers.EndUpdate();
            renderingPeers = false;
        }
        // Rebuilding the rows clears the native keyboard position even when selection is restored.
        if (peers.SelectedItems.Count == 1)
        {
            var selected = peers.SelectedItems[0];
            selected.Focused = true;
            if (peers.Focused) selected.EnsureVisible();
        }
        RefreshConnectionPresentation();
    }

    private void FocusDeviceList(string? endedFingerprint = null)
    {
        if (!OnConnectionPage || supportSession || terminating || !peers.CanSelect) return;
        peers.Select();
        if (FleetBusy || (endedFingerprint ?? computerStore.SelectedFingerprint) is not { Length: > 0 } saved) return;
        foreach (Forms.ListViewItem item in peers.Items)
        {
            if (item.Tag is not Peer peer || !StringComparer.OrdinalIgnoreCase.Equals(peer.Fingerprint, saved)) continue;
            item.Selected = item.Focused = true;
            if (selectedPeer != peer) SelectPeer(peer);
            item.EnsureVisible();
            break;
        }
    }

    private void SelectPeerFromList()
    {
        // Headers remain interactive during support so their layout can be
        // adjusted; selecting a row must never replace an active target.
        if (renderingPeers || supportSession || pairingBusy || terminating) return;
        if (peers.SelectedItems.Count == 0 || peers.SelectedItems[0].Tag is not Peer peer) return;
        computerStore.RememberSelection(peer);
        SelectPeer(peer);
    }

    private void SelectPeer(Peer peer)
    {
        InvalidateInputSession();
        selectedPeer = peer; selectedFingerprint = peer.Fingerprint; host.SetText(peer.Host); selectedPeerName.SetText(DeviceDisplayName(peer));
        selectedPeerAddress.SetText(() => PrivateInternet
            ? !peer.HasEndpoint ? UiText.Get("ConnectionOffline") : InternetSettings.IsSupportId(peer.Host) ? UiText.InternetReady : UiText.LanFallbackReady
            : peer.Host);
        connectionState.SetText(SelectedConnectionHint);
        code.SetText("");
        RefreshControllerControls();
    }

    private (string Fingerprint, long Until)? shutdownNotice;
    private string SelectedConnectionHint() =>
        shutdownNotice is { } notice && selectedPeer?.Fingerprint == notice.Fingerprint && Environment.TickCount64 < notice.Until
            ? UiText.Get("ConnectionRemoteShuttingDown") :
        !PrivateInternet ? UiText.EnterDisplayedCode :
        selectedPeer == null ? UiText.PrivateConnectInstructions :
        fleet.TryGetValue(DeviceKey(selectedPeer), out var device) && !device.Online
            ? OfflineHint(selectedPeer) : device?.SignInReady == true ? UiText.Get("ConnectionSignInReady") : UiText.ConnectionInstructions;

    internal static string OfflineHint(Peer peer) =>
        UiText.Get(peer.IsAndroid ? "ConnectionSharePhone" : "ConnectionCheckSupport");

    private async Task PairSelectedAsync(Peer? freshPeer = null, CancellationToken ct = default)
    {
        if (!new UpdateAdminStore(root).CanControl) return;
        if (supportSession) { connectionState.SetText(() => UiText.EndSupportBeforeNewCode); return; }
        if (selectedPeer is { HasEndpoint: false }) { connectionState.SetText(SelectedConnectionHint); return; }
        if (removingComputer || pairingBusy || FleetBusy || fleetRefreshing || string.IsNullOrWhiteSpace(host.Text)) { connectionState.SetText(() => PrivateInternet ? UiText.SelectComputer : UiText.ChoosePcPeriod); return; }
        if (!PrivateInternet && (code.Text.Length != 6 || !code.Text.All(char.IsAsciiDigit))) { connectionState.SetText(() => UiText.CodeMustBeSixDigits); code.Focus(); return; }
        if (freshPeer != null && (!PrivateInternet || selectedPeer != freshPeer)) return;
        if (PrivateInternet && freshPeer == null && !SaveWanAddress()) return;
        if (freshPeer == null && selectedPeer != null) computerStore.RememberSelection(selectedPeer);
        pairingBusy = true; synchronizingAgent = false; pairButton.Enabled = false; discoverButton.Enabled = false; code.Enabled = false; host.Enabled = false; operationGeneration++; int generation = operationGeneration; sessionGeneration++; liveFrameFresh = false; var pairingCts = CancellationTokenSource.CreateLinkedTokenSource(ct); pairingLifetime = pairingCts;
        RemoteClient? pairedClient = null;
        updateProgressArea.Visible = false;
        try
        {
            // Ending support rotates the private invitation, including for a LAN peer.
            // Rebind before pairing so its authentication secret is never stale.
            if (freshPeer == null && PrivateInternet && selectedPeer is { } previous)
            {
                var fresh = await FindDevicesAsync(1500, pairingCts.Token);
                if (fresh.Members != null && !RosterBusy && !quitting && !IsDisposed) ApplyRoster(fresh.Members);
                if (PeerDiscovery.Rebind(previous, fresh.Peers) is not { } found)
                {
                    if (fleet.TryGetValue(DeviceKey(previous), out var known))
                    {
                        if (known.Online && !previous.IsAndroid) discoveryRefreshGate.WindowsPeerLost(Environment.TickCount64);
                        fleet[DeviceKey(previous)] = known with { Online = false, State = "offline", Detail = "" };
                    }
                    throw new IOException(OfflineHint(previous));
                }
                selectedPeer = found;
                selectedFingerprint = selectedPeer.Fingerprint;
                host.SetText(selectedPeer.Host);
            }
            string targetAddress = host.Text.Trim();
            int targetPort = selectedPeer?.Port is > 0 and < 65536 ? selectedPeer.Port : 45832;
            string privateSupportId = selectedPeer?.SupportId ?? "";
            if (PrivateInternet && privateSupportId.Length == 0 && InternetSettings.IsSupportId(targetAddress)) privateSupportId = targetAddress;
            if (PrivateInternet && privateSupportId.Length == 0) throw new InvalidOperationException(UiText.PrivateLanPeerNeedsUpdate);
            var peer = new Peer(selectedPeer?.Name ?? targetAddress, targetAddress, targetPort,
                selectedFingerprint, privateSupportId, selectedPeer?.Platform ?? "");
            // Rebinding just ran discovery. Don't start a second route probe inside connection.candidates.
            pairedClient = PrivateInternet && peer.IsAndroid ? RemoteClient.ForDiscoveredPeer(peer, root)
                : new RemoteClient(InternetSettings.Target(peer, root)) { AdminRoot = root };
            pairedClient.RouteFailed = RecordRouteFailure;
            client = pairedClient; connectionState.SetText(() => UiText.Pairing); SetFooterMessage(() => UiText.Pairing); UpdateHeader(); RefreshFooter();
            using (var handshake = CancellationTokenSource.CreateLinkedTokenSource(pairingCts.Token))
            {
                handshake.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.PairingHandshakeSeconds));
                try { await pairedClient.PairAsync(PrivateInternet ? "" : code.Text, handshake.Token); }
                catch (OperationCanceledException) when (!pairingCts.IsCancellationRequested) { throw new TimeoutException(UiText.PairingTimedOut); }
            }
            await pairedClient.PreferDirectAtSessionStartAsync(pairingCts.Token);
            if (!managedRoster)
            {
                computerStore.AllowAgain(pairedClient.Connection.Fingerprint, fleet.Values);
                computerStore.AllowAgain(targetAddress, fleet.Values);
            }
            pairedClient.Save(ConnectionPath);
            var heartbeat = await pairedClient.HeartbeatAsync(pairingCts.Token);
            if (generation != operationGeneration || !ReferenceEquals(pairedClient, client)) return;
            await PrepareSupportAsync(pairedClient, heartbeat, generation, pairingCts.Token, allowSynchronization: freshPeer == null);
            if (generation != operationGeneration || !ReferenceEquals(pairedClient, client)) return;
            synchronizingAgent = false; updateProgressArea.Visible = false; supportSession = true; heartbeatHealthy = RemoteClient.CompatibleTarget(pairedClient.Connection, heartbeat); powerHold ??= PowerHold.Acquire();
            StartHeartbeat(); SelectRole(1); SelectControllerPage(1); code.SetText("");
            connectionState.SetText(() => UiText.SessionEstablished); SetFooterMessage(() => UiText.SessionEstablished); SetFooterDetail(() => UiText.LoadingMeasurements); RefreshFooter(); _ = LoadInitialRemoteStateAsync(generation);
        }
        catch (OperationCanceledException) { if (pairedClient != null) _ = EndSessionBestEffortAsync(pairedClient); if (generation == operationGeneration) { connectionState.SetText(() => UiText.ConnectionCancelledPeriod); SetFooterMessage(() => UiText.ConnectionCancelled); SetFooterDetail(() => UiText.RetryDisplayedCode); } }
        catch (RemoteOperationException ex) when (ex.Code == "device_shutting_down" && pairedClient != null)
        {
            if (generation == operationGeneration) await EndRemoteSupportAsync(pairedClient, ex.Code);
            if (freshPeer != null) throw;
        }
        catch (Exception ex)
        {
            bool retained = pairedClient != null && await TryRetainFailedSynchronizationAsync(pairedClient, generation);
            if (pairedClient != null && !retained) _ = EndSessionBestEffortAsync(pairedClient);
            if (generation == operationGeneration) { ShowSynchronizationFailure(ConnectionFailureText(ex), ex); RefreshFooter(); }
            if (freshPeer != null) throw new RemoteOperationException("connection_failed", ConnectionFailureText(ex));
        }
        finally
        {
            bool ownsPairing = ReferenceEquals(pairingLifetime, pairingCts);
            if (ownsPairing)
            {
                if (updateProgressArea.Visible && !supportSession)
                {
                    updateProgressText.SetText(() => UiText.SynchronizationInterrupted);
                    updateProgressText.ForeColor = DestructiveText; updateProgressFill.BackColor = DestructiveText;
                }
                pairingLifetime = null;
                synchronizingAgent = false;
                pairingCts.Dispose();
            }
            if (ownsPairing || generation == operationGeneration) { pairingBusy = false; discoverButton.Enabled = true; UpdateHeader(); RefreshControllerControls(); RefreshFooter(); }
        }
    }

    private async Task PrepareSupportAsync(RemoteClient target, JsonElement heartbeat, int generation, CancellationToken ct, bool allowSynchronization = true)
    {
        target.ObserveDesktopHeartbeat(heartbeat);
        clientUpToDate = RemoteClient.BinaryMatched(heartbeat);
        if (RemoteClient.CompatibleTarget(target.Connection, heartbeat)) return;
        if (target.Connection.IsAndroid) throw new IOException("The Android support session is not ready.");
        if (!RemoteClient.RequiresLegacyUpdate(heartbeat)) throw new IOException(UiText.ConnectBeforeAction);
        if (!allowSynchronization) throw new IOException("This PC requires an update. Connect in the Windows app to synchronize it.");
        synchronizingAgent = true;
        connectionState.SetText(() => UiText.AgentSynchronizing); SetFooterMessage(() => UiText.AgentSynchronizing); SetFooterDetail(() => UiText.TransferValidateVersion);
        ShowUpdateProgress(new AgentUpdateProgress("idle", 0, 0)); UpdateHeader(); RefreshControllerControls(); RefreshFooter();
        using var synchronization = CancellationTokenSource.CreateLinkedTokenSource(ct);
        synchronization.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.ControllerSynchronizationSeconds));
        try { await SynchronizeClientAsync(target, generation, synchronization.Token); }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested) { throw new TimeoutException(UiText.SynchronizationTimedOut); }
        finally { synchronizingAgent = false; }
    }

    private async Task SynchronizeClientAsync(RemoteClient target, int generation, CancellationToken ct)
    {
        var progress = new Progress<AgentUpdateProgress>(value =>
        {
            if (!IsDisposed && generation == operationGeneration && ReferenceEquals(target, client) && (pairingBusy || clientUpdateBusy))
                ShowUpdateProgress(value);
        });
        target.AdminRoot = root;
        await SupportPlatform.SynchronizeAgentAsync(target, ct, progress);
        await target.RestoreLanAfterUpdateAsync(ct);
        if (generation == operationGeneration && ReferenceEquals(target, client)) clientUpToDate = true;
    }

    private async Task<bool> TryRetainFailedSynchronizationAsync(RemoteClient target, int generation)
    {
        try
        {
            using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            await target.CloseHeartbeatChannelAsync();
            JsonElement heartbeat = await target.HeartbeatAsync(deadline.Token);
            if (!RemoteClient.CompatibleTarget(target.Connection, heartbeat) || generation != operationGeneration || !ReferenceEquals(target, client)) return false;
            target.ObserveDesktopHeartbeat(heartbeat);
            clientUpToDate = RemoteClient.BinaryMatched(heartbeat);
            supportSession = heartbeatHealthy = true; powerHold ??= PowerHold.Acquire();
            SelectRole(1); SelectControllerPage(0); code.SetText(""); StartHeartbeat();
            return true;
        }
        catch { return false; }
    }

    private async Task UpdateConnectedClientAsync()
    {
        if (client is not { } target || !CanUpdateClient(supportSession, hasClient: true, pairingBusy, clientUpdateBusy, terminating, clientUpToDate) || action != null)
            return;
        if (Forms.MessageBox.Show(this, UiText.UpdateClientConfirmation, UiText.UpdateClientConfirmationTitle,
            Forms.MessageBoxButtons.YesNo, Forms.MessageBoxIcon.Warning) != Forms.DialogResult.Yes)
            return;

        // Re-check the target after the confirmation dialog yielded to other UI
        // events, then run the same authenticated update protocol used by pairing.
        if (!CanUpdateClient(supportSession, hasClient: client != null, pairingBusy, clientUpdateBusy, terminating, clientUpToDate) || action != null || !ReferenceEquals(target, client))
            return;

        bool resumeStream = liveStream != null;
        clientUpdateBusy = true;
        clientUpdateLifetime = new CancellationTokenSource();
        int generation = ++operationGeneration;
        sessionGeneration++;
        heartbeatLifetime?.Cancel();
        if (resumeStream)
            StopStream(() => UiText.ViewingSuspended);
        else
        {
            liveFrameFresh = false;
            liveBadge.Visible = false;
            ReleaseHeldInputForCurrentSession();
            RefreshInputStatus();
        }
        heartbeatHealthy = false;
        connectionState.SetText(() => UiText.AgentSynchronizing);
        SetFooterMessage(() => UiText.AgentSynchronizing);
        SetFooterDetail(() => UiText.TransferValidateVersion);
        ShowUpdateProgress(new AgentUpdateProgress("idle", 0, 0));
        UpdateHeader(); RefreshControllerControls(); RefreshFooter();

        var lifetime = clientUpdateLifetime!;
        bool synchronizationSucceeded = false;
        try
        {
            using var synchronization = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
            synchronization.CancelAfter(TimeSpan.FromSeconds(SupportOperationTimeouts.ControllerSynchronizationSeconds));
            await SynchronizeClientAsync(target, generation, synchronization.Token);
            synchronizationSucceeded = true;
            if (generation != operationGeneration || !ReferenceEquals(target, client)) return;

            heartbeatHealthy = await ConfirmHealthySessionAsync(target, synchronization.Token);
            if (generation != operationGeneration || !ReferenceEquals(target, client)) return;
            synchronization.Token.ThrowIfCancellationRequested();
            updateProgressArea.Visible = false;
            connectionState.SetText(() => UiText.SessionEstablished);
            SetFooterMessage(() => UiText.ActiveVersionsSynchronized);
            SetFooterDetail(() => heartbeatHealthy ? UiText.SessionEstablished : UiText.ReconnectionInProgress);
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested || terminating)
        {
        }
        catch (OperationCanceledException)
        {
            if (generation == operationGeneration && ReferenceEquals(target, client) && !terminating)
                ShowSynchronizationFailure(UiText.SynchronizationTimedOut);
        }
        catch (Exception ex)
        {
            if (generation == operationGeneration && ReferenceEquals(target, client) && !terminating)
                ShowSynchronizationFailure(ConnectionFailureText(ex), ex);
        }
        finally
        {
            if (ReferenceEquals(clientUpdateLifetime, lifetime)) clientUpdateLifetime = null;
            lifetime.Dispose();
            if (generation == operationGeneration && ReferenceEquals(target, client))
            {
                clientUpdateBusy = false;
                StartHeartbeat();
                UpdateHeader(); RefreshControllerControls(); RefreshInputStatus(); RefreshFooter();
                if (synchronizationSucceeded && resumeStream && rolePages.SelectedIndex == 1 && controllerPages.SelectedIndex == 1)
                    _ = StartStreamAsync();
            }
        }
    }

    internal static string ConnectionFailureText(Exception ex) => ex switch
    {
        RemoteOperationException { Code: "session_busy" } => UiText.DeviceInUse,
        RemoteOperationException { Code: "access_denied" } => UiText.Get("ConnectionVerifyAccess"),
        EndOfStreamException => UiText.ConnectionInterruptedHeading,
        _ when ex.GetBaseException() is OperationCanceledException or System.Net.Sockets.SocketException => UiText.Get("ConnectionNoReply"),
        _ => ex.Message
    };

    private void ShowSynchronizationFailure(string detail, Exception? error = null)
    {
        connectedUpdateProgress = null;
        connectedUpdateReport = null;
        updateExplanation.SetText(detail);
        updateRemaining.SetText("—");
        selectedPeerAddress.SetText(() => UiText.ConnectionFailed);
        RecordConnectionError("synchronization_failed", DiagnosticContext(), error);
        updateProgressText.SetText(() => UiText.SynchronizationInterrupted);
        updateProgressText.ForeColor = DestructiveText;
        updateProgressFill.BackColor = DestructiveText;
        updateProgressTrack.AccessibleName = updateProgressText.Text;
        connectionState.SetText(() => UiText.FailurePrefix + detail);
        SetFooterMessage(() => UiText.ConnectionFailed);
        footerDetail = detail;
    }

    private static async Task<bool> ConfirmHealthySessionAsync(RemoteClient target, CancellationToken ct)
    {
        try
        {
            return RemoteClient.CompatibleTarget(target.Connection, await target.HeartbeatAsync(ct));
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested)
        {
            return false;
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch
        {
            return false;
        }
    }

    private async Task LoadInitialRemoteStateAsync(int generation)
    {
        try
        {
            if (client == null || !client.DesktopReady) return;
            if (client.Connection.IsAndroid || client.ScreenShareOnly)
            {
                if (liveStream == null) _ = StartStreamAsync();
                await LoadMonitorsAsync(generation);
                return;
            }
            _ = RememberConnectedWakeAdapterAsync(client);
            if (liveStream == null) _ = StartStreamAsync();
            var resourcesTask = RefreshResourcesAsync(); var monitorsTask = LoadMonitorsAsync(generation); currentDirectory = ""; fileDirectory.SetText(""); var filesTask = BrowseFilesAsync(); await Task.WhenAll(resourcesTask, monitorsTask, filesTask); if (generation != operationGeneration) return; SetFooterDetail(() => UiText.MeasurementsFilesLoaded); RefreshFooter();
        }
        catch (Exception ex) { SetFooterMessage(() => UiText.SessionPartiallyLoaded); footerDetail = ex.Message; RefreshFooter(); }
    }

    private async Task LoadMonitorsAsync(int generation)
    {
        try
        {
            if (client == null) return;
            var data = RemoteClient.Require(await client.CallAsync("monitors", seconds: 15));
            if (generation != operationGeneration || IsDisposed) return;
            var choices = data.EnumerateArray().Select((item, index) => new MonitorChoice(
                item.Int("index", index),
                () => item.TryGetProperty("primary", out var primary) && primary.GetBoolean() ? UiText.PrimaryMonitor : UiText.Format(UiText.MonitorNumber, index + 1))).ToArray();
            if (choices.Length == 0) return;
            // Updating labels on the same display must not restart a freshly opened stream.
            refreshingMonitorLabels = MonitorValue() == choices[0].Index;
            monitor.BeginUpdate();
            try
            {
                monitor.Items.Clear();
                monitor.Items.AddRange(choices);
                monitor.SelectedIndex = 0;
            }
            finally { monitor.EndUpdate(); refreshingMonitorLabels = false; }
        }
        catch
        {
            // The default monitor remains usable when a peer cannot enumerate
            // its desktop layout yet; the screenshot call reports its own error.
        }
    }

    private void StartHeartbeat()
    {
        shutdownNotice = null;
        heartbeatLifetime?.Cancel(); heartbeatLifetime = new CancellationTokenSource(); heartbeatTask = HeartbeatLoopAsync(heartbeatLifetime.Token);
    }

    private async Task HeartbeatLoopAsync(CancellationToken ct)
    {
        if (client is not { } target) return;
        WindowsConsolePosition? previous = null;
        // A silent peer is unreachable, not proof of shutdown. Honor the receiver's reconnect window.
        var grace = target.Connection.IsAndroid ? TimeSpan.FromSeconds(30) : SupportSession.HeartbeatTimeout + SupportSession.DisconnectGrace;
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(grace);
        var heartbeatToken = deadline.Token;
        while (!heartbeatToken.IsCancellationRequested && ReferenceEquals(target, client))
        {
            try
            {
                var heartbeat = await target.HeartbeatAsync(heartbeatToken);
                if (heartbeatToken.IsCancellationRequested || !ReferenceEquals(target, client)) break;
                heartbeatHealthy = RemoteClient.CompatibleTarget(target.Connection, heartbeat);
                if (heartbeatHealthy || !target.Connection.IsAndroid) deadline.CancelAfter(grace);
                if (heartbeatHealthy && !target.Connection.IsAndroid)
                {
                    var (changed, resume) = target.ObserveDesktopHeartbeat(heartbeat);
                    previous = target.DesktopGeneration == 0 ? WindowsConsolePosition.Read(heartbeat) : null;
                    if (changed || resume)
                    {
                        await RefreshDesktopAsync(target, changed, resume, ct);
                        if (ct.IsCancellationRequested || !ReferenceEquals(target, client)) break;
                    }
                }
                clientUpToDate = RemoteClient.BinaryMatched(heartbeat);
                phoneInputAllowed = !target.Connection.IsAndroid || heartbeat.TryGetProperty("inputAllowed", out var allowed) && allowed.ValueKind == JsonValueKind.True;
                if (!heartbeatHealthy)
                {
                    liveFrameFresh = false;
                    ReleaseHeldInputForCurrentSession();
                }
                else
                {
                    RecordSupportContact(target, liveStream != null && liveFrameFresh ? target.ScreenRoute : target.HeartbeatRouteName);
                    bool switchPhone = target.Connection.IsAndroid && target.ScreenRoute == "Relay" &&
                        target.HeartbeatRouteName == "Direct WAN" && target.Connection.PhoneWan?.Active == true;
                    bool restoreLan = target.RestoringLanAfterUpdate && target.ScreenRoute is ("Relay" or "Direct WAN") &&
                        RemoteClient.IsLanAddress(target.Connection.DirectHost);
                    if ((switchPhone || restoreLan) && !powerBusy && !target.SignInDesktopInput && liveFrameFresh && liveStream != null)
                    {
                        StopStream(() => UiText.WaitingFreshFrame);
                        await target.CloseInputChannelAsync();
                        if (ct.IsCancellationRequested || !ReferenceEquals(target, client)) break;
                        if (!powerBusy && controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
                    }
                    if (!target.FollowsDesktop && liveStream != null && streamStartedUtc is { } started &&
                        WaitingForSignInFrame(target.SignInDesktopInput, liveFrameFresh, DateTimeOffset.UtcNow - started))
                    {
                        streamOverlay.SetText(() => UiText.Get("WaitingForLockScreen"));
                        streamOverlay.Visible = true;
                    }
                    else if (target.DesktopReady && !target.ScreenSwitchingDesktop && !liveFrameFresh && liveStream != null)
                    {
                        using var refresh = CancellationTokenSource.CreateLinkedTokenSource(heartbeatToken);
                        if (target.DesktopGeneration > 0) refresh.CancelAfter(750);
                        try { RemoteClient.Require(await target.CallAsync("screen.refresh", ct: refresh.Token, seconds: 5)); }
                        catch (Exception ex) when (target.DesktopGeneration > 0 && !heartbeatToken.IsCancellationRequested &&
                            ex is IOException or System.Net.Sockets.SocketException or OperationCanceledException or RemoteOperationException)
                        { /* A desktop pipe can close independently of the authenticated heartbeat. */ }
                    }
                    if (inputState.Suspended) BeginInputRecovery();
                }
                PostUi(() => { UpdateHeader(); RefreshInputStatus(); });
            }
            catch (OperationCanceledException) when (heartbeatToken.IsCancellationRequested) { break; }
            catch (RemoteOperationException ex) when (ex.Code is "device_shutting_down" or "session_ended")
            {
                if (!ct.IsCancellationRequested) await EndRemoteSupportAsync(target, ex.Code);
                break;
            }
            catch (RemoteOperationException ex) when (ex.Code == "access_denied")
            {
                if (!ct.IsCancellationRequested && ReferenceEquals(target, client))
                {
                    var context = DiagnosticContext();
                    if (target.DesktopGeneration == 0 && previous != null && !powerBusy && !clientUpdateBusy &&
                        PrivateInternet && isUpdateAdmin && selectedPeer is { } peer && peer.Fingerprint == target.Connection.Fingerprint)
                    {
                        if (await FollowConsoleAsync(target, peer, previous, ct) || ct.IsCancellationRequested ||
                            !ReferenceEquals(client, target)) break;
                    }
                    if (await TerminateControllerSessionAsync(remoteSessionEnded: true) && PrivateInternet &&
                        !target.Connection.IsAndroid && selectedPeer?.Fingerprint == target.Connection.Fingerprint)
                    {
                        await DiscoverAsync(false);
                        if (fleet.GetValueOrDefault(target.Connection.Fingerprint) is { Online: true, SignInReady: true })
                        {
                            diagnostics.Record("windows_sign_out", context);
                            break;
                        }
                    }
                    RecordConnectionError("connection_lost", context, ex);
                }
                break;
            }
            catch (Exception ex)
            {
                if (heartbeatToken.IsCancellationRequested || !ReferenceEquals(target, client)) break;
                RecordIncident("connection_lost", ex);
                heartbeatHealthy = false; liveFrameFresh = false; ReleaseHeldInputForCurrentSession(); SetFooterMessage(() => UiText.Reconnecting); footerDetail = ex.Message;
                if (target.ResetLostPhoneWan())
                {
                    // Router renewal can invalidate the viewer and input sockets together.
                    bool restartViewer = liveStream != null;
                    if (restartViewer) StopStream(() => UiText.WaitingFreshFrame);
                    await target.CloseInputChannelAsync();
                    if (heartbeatToken.IsCancellationRequested || !ReferenceEquals(target, client)) break;
                    if (restartViewer && controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
                    continue;
                }
                PostUi(() =>
                {
                    if (ct.IsCancellationRequested || !ReferenceEquals(target, client)) return;
                    DelayReconnectWarning(() => UiText.SessionRetrying); liveBadge.Visible = false; UpdateHeader(); RefreshInputStatus(); RefreshFooter();
                });
            }
            int delay = target.DesktopGeneration == 0 ? 5000 : target.UserDesktopPaused ? 1000 :
                target.ScreenSwitchingDesktop || !target.DesktopReady ? 35 : 1000;
            try { await target.DesktopChanged.WaitAsync(delay, heartbeatToken); } catch (OperationCanceledException) { break; }
        }
        if (deadline.IsCancellationRequested && !ct.IsCancellationRequested && ReferenceEquals(target, client))
            await TerminateControllerSessionAsync(remoteSessionEnded: true);
    }

    private async Task RefreshScreenAsync()
    {
        RequireClient(); var watch = Stopwatch.StartNew(); var data = RemoteClient.Require(await client!.CallAsync("screenshot", new { monitor = MonitorValue() }, seconds: 30)); Present(data.Deserialize<ScreenFrame>(Json.Options)!); streamStatus.SetText(() => StreamStatusWithRoute(UiText.Format(UiText.FreshFrameTime, watch.Elapsed.TotalMilliseconds))); SetFooterDetail(() => streamStatus.Text); RefreshFooter();
    }

    private async Task StartStreamAsync()
    {
        if (liveStream != null || client == null || trayVisible || rolePages.SelectedIndex != 1) return;
        if (!client.DesktopReady)
        {
            WaitForDesktopFrame();
            return;
        }
        if (WindowState == Forms.FormWindowState.Minimized) { resumeViewingAfterMinimize = true; return; }
        try { RequireClient(); } catch (Exception ex) { streamStatus.SetText(ex.Message); return; }
        LoadViewerPreferences();
        RemoteClient target = client;
        int generation = sessionGeneration;
        var lifetime = new CancellationTokenSource();
        phoneKeepAliveBackoffUntil = null;
        streamFailed = resumeStreamButton.Visible = false;
        liveStream = lifetime; streamStartedUtc = DateTimeOffset.UtcNow; streamFrames = 0; streamBytes = 0; streamCodec = ""; streamOverlay.Visible = true; streamOverlay.SetText(() => UiText.ConnectingStream);
        try
        {
            while (!lifetime.IsCancellationRequested && ReferenceEquals(liveStream, lifetime) && ReferenceEquals(target, client) &&
                (generation == sessionGeneration || target.FollowsDesktop))
            {
                if (!heartbeatHealthy || !target.DesktopReady) { await Task.Delay(250, lifetime.Token); continue; }
                try
                {
                    bool presentedSignIn = false, firstFrame = true;
                    await target.StreamAdaptiveAsync(frame =>
                    {
                        if (frame.TransitionSource != null)
                        {
                            if (ReferenceEquals(target, client)) Present(frame, lifetime, sessionGeneration);
                            else frame.Dispose();
                            return Task.CompletedTask;
                        }
                        if (target.FollowsDesktop)
                        {
                            if (!target.DesktopReady || target.ScreenSwitchingDesktop || frame.DesktopGeneration != target.DesktopGeneration)
                            { frame.Dispose(); return Task.CompletedTask; }
                            generation = sessionGeneration;
                        }
                        if (!lifetime.IsCancellationRequested && ReferenceEquals(liveStream, lifetime) && generation == sessionGeneration &&
                            ReferenceEquals(target, client) && supportSession && (!frame.SignedOut || !target.ScreenSwitchingDesktop))
                        {
                            if (!frame.SignedOut && target.SignInDesktopInput)
                            {
                                if (restartDesktopFrame != null) selectingSignInField = false;
                                else target.SignInDesktopInput = false;
                                target.ScreenSwitchingDesktop = false;
                                ReleaseHeldInputForCurrentSession();
                            }
                            Present(frame, lifetime, generation);
                            if (firstFrame)
                            {
                                firstFrame = false;
                                string route = target.ScreenRoute;
                                PostUi(() => { if (ReferenceEquals(target, client) && generation == sessionGeneration) RecordSupportContact(target, route); });
                            }
                            if (target.RestoringLanAfterUpdate && target.ScreenRoute == "Direct LAN")
                            {
                                target.RestoringLanAfterUpdate = false;
                                diagnostics.Record("direct_lan_restored_after_update", DiagnosticContext());
                            }
                            if (!frame.SignedOut && restartDesktopFrame?.TrySetResult() == true)
                                diagnostics.Record("restart_desktop_frame", DiagnosticContext());
                            else if (frame.SignedOut && restartDesktopFrame != null && !presentedSignIn)
                            {
                                presentedSignIn = true;
                                diagnostics.Record("restart_sign_in_frame", DiagnosticContext());
                            }
                        }
                        else frame.Dispose();
                        return Task.CompletedTask;
                    }, (codec, reason) => SetStreamCodec(codec, reason), StreamPolicy.MaximumFps, MonitorValue(), StreamPolicy.LiveStreamSeconds, lifetime.Token, economyPreferred,
                        desktopSwitching: () => PostUi(() =>
                        {
                            if (!ReferenceEquals(liveStream, lifetime) || !ReferenceEquals(target, client)) return;
                            if (target.ScreenSwitchingDesktop) WaitForDesktopFrame();
                            if (target.UserDesktopPaused)
                            {
                                viewerFrame = null;
                                streamOverlay.SetText(() => UiText.Get("WaitingForUserDesktop"));
                                streamOverlay.Visible = true;
                            }
                            ReleaseHeldInputForCurrentSession();
                        }));
                }
                catch (Exception ex) when (!lifetime.IsCancellationRequested && IsRecoverableStreamFailure(ex))
                {
                    if (ex is not OperationCanceledException) RecordIncident("stream_interrupted", ex);
                    // Renew expired or interrupted streams inside the same authenticated session.
                    ClearTransition();
                    liveFrameFresh = false; liveBadge.Visible = false;
                    DelayReconnectWarning(() => UiText.ReconnectingStream);
                    streamStatus.SetText(() => UiText.WaitingFreshFrame); RefreshInputStatus();
                    ReleaseHeldInputForCurrentSession();
                    await Task.Delay(500, lifetime.Token);
                }
            }
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
        catch (RemoteOperationException ex) when (ex.Code is "device_shutting_down" or "session_ended")
        {
            if (!lifetime.IsCancellationRequested && ReferenceEquals(liveStream, lifetime))
                await EndRemoteSupportAsync(target, ex.Code);
        }
        catch (Exception ex)
        {
            if (ReferenceEquals(liveStream, lifetime))
            {
                RecordIncident("stream_failed", ex);
                streamFailed = true;
                streamStatus.SetText(() => UiText.StreamInterruptedPrefix + ex.Message);
            }
        }
        finally
        {
            if (ReferenceEquals(liveStream, lifetime))
            {
                liveStream = null;
                viewerHandoff = null;
                ClearTransition();
                monitor.Enabled = true;
                liveFrameFresh = false;
                liveBadge.Visible = false;
                RefreshStreamResume();
                RefreshInputStatus();
            }
            lifetime.Dispose();
            if (generation == sessionGeneration && ReferenceEquals(target, client)) ReleaseHeldInputForCurrentSession();
        }
    }

    private void StopStream(Func<string> message, bool releaseInput = true)
    {
        CloseChat();
        ClearReconnectWarning();
        var target = client;
        var running = liveStream;
        liveStream = null;
        viewerHandoff = null;
        ClearTransition();
        running?.Cancel();
        streamFailed = resumeStreamButton.Visible = false; monitor.Enabled = true;
        liveFrameFresh = false; liveBadge.Visible = false; streamOverlay.Visible = true; streamOverlay.SetText(message); streamStatus.SetText(message); RefreshInputStatus();
        if (releaseInput && target != null) ReleaseHeldInputForCurrentSession();
    }

    private void Present(ScreenFrame frame)
    {
        lastPresentedAt = DateTimeOffset.UtcNow;
        if (InvokeRequired)
        {
            PostUi(() => Present(frame));
            return;
        }
        ClearReconnectWarning();
        displayedTransition = null;
        geometry = frame.Geometry; using var ms = new MemoryStream(Convert.FromBase64String(frame.Data)); using var image = Image.FromStream(ms); ShowFrame(new BitmapLease(new Bitmap(image))); liveFrameFresh = true; liveBadge.Visible = true; streamOverlay.Visible = false; RefreshInputStatus();
        if (liveStream != null && streamStartedUtc is { } started)
        {
            streamFrames++; streamBytes += frame.Data.Length; double seconds = Math.Max(0.001, (DateTimeOffset.UtcNow - started).TotalSeconds); double fps = streamFrames / seconds; double mbps = streamBytes * 8 / seconds / 1_000_000d; streamStatus.SetText(() => StreamStatusWithRoute(UiText.Format(UiText.StreamMetrics, fps, mbps, frame.CaptureEncodeMs))); SetFooterDetail(() => streamStatus.Text); RefreshFooter();
        }
        else streamStatus.SetText(() => UiText.Format(UiText.CaptureMetrics, frame.CapturedUtc.ToLocalTime(), frame.CaptureEncodeMs));
    }

    private void SetStreamCodec(string codec, string? reason)
    {
        string label = codec.Equals("h264", StringComparison.OrdinalIgnoreCase) ? "H.264" : string.IsNullOrWhiteSpace(reason) ? "JPEG" : "JPEG fallback";
        PostUi(() =>
        {
            if (liveStream == null) return;
            streamCodec = label;
            RefreshViewerControls();
            if (streamFrames == 0) streamStatus.SetText(label);
            SetFooterDetail(() => streamStatus.Text); RefreshFooter();
        });
    }

    private void Present(DecodedStreamFrame frame, CancellationTokenSource stream, int generation)
    {
        lastPresentedAt = DateTimeOffset.UtcNow;
        if (InvokeRequired)
        {
            if (IsDisposed || !IsHandleCreated) { frame.Dispose(); return; }
            PostUi(() => Present(frame, stream, generation));
            return;
        }
        try
        {
            // A decoded frame can still be queued on the UI thread after switching devices.
            if (stream != liveStream || generation != sessionGeneration || stream.IsCancellationRequested) return;
            // Keep the existing, view-only Windows picture until the new source has pixels.
            // A blank sample never extends its lifetime or counts as a fresh presentation.
            if (frame.SignedOut && (frame.TransitionSource is { CanHold: true } ||
                displayedTransition is { CanHold: true } && TransitionVisible) && !DesktopCapture.HasVisiblePixels(frame.Pixels)) return;
            if (frame.TransitionSource is { } source)
            {
                if (!frame.SignedOut || !heartbeatHealthy || !supportSession || client is not { FollowsDesktop: true, ScreenSwitchingDesktop: true } target ||
                    target.TransitionSource != source || Environment.TickCount64 - frame.ReceivedAt >= 500) return;
                if (liveFrameFresh) WaitForDesktopFrame(replacingNow: true);
                geometry = null;
                ShowFrame(frame.TakeImage(), frame);
                streamOverlay.Visible = false;
                transitionReceived = frame.ReceivedAt;
                if (displayedTransition != source)
                {
                    displayedTransition = source;
                    screen.Update();
                    streamStatus.SetText(() => StreamStatusWithRoute("JPEG"));
                    RefreshInputStatus();
                    diagnostics.Record("transition_video_started", DiagnosticContext());
                    _ = ExpireTransitionAsync(source);
                }
                return;
            }
            if (client?.UserDesktopPaused == true) return;
            if (client is { FollowsDesktop: true } owner && (owner.ScreenSwitchingDesktop || !owner.DesktopReady || frame.DesktopGeneration != owner.DesktopGeneration)) return;
            displayedTransition = null;
            geometry = frame.Geometry;
            ClearReconnectWarning();
            bool firstDesktopFrame = !liveFrameFresh && client?.FollowsDesktop == true;
            ShowFrame(frame.TakeImage(), frame); liveFrameFresh = true; liveBadge.Visible = true; streamOverlay.Visible = false;
            if (firstDesktopFrame)
            {
                lastStreamStatistics = 0;
                awaitingSignInPaint = frame.SignedOut;
                diagnostics.Record("desktop_frame_presented",
                    DiagnosticContext() with { DesktopTiming = client?.VideoTiming(frame.DesktopGeneration) });
                if (viewerHandoff != null)
                {
                    screen.Update();
                    _ = LoadMonitorsAsync(operationGeneration);
                }
            }
            RefreshInputStatus();
            if (awaitingSignInPaint && frame.SignedOut && displayedFrame is { } surface && DesktopCapture.HasVisiblePixels(surface.Image))
            {
                awaitingSignInPaint = false;
                diagnostics.Record("sign_in_nonblack_frame",
                    DiagnosticContext() with { DesktopTiming = client?.VideoTiming(frame.DesktopGeneration) });
            }
            if (string.IsNullOrEmpty(streamCodec)) streamCodec = frame.Codec.Equals("h264", StringComparison.OrdinalIgnoreCase) ? "H.264" : "JPEG";
            if (liveStream != null && streamStartedUtc is { } started)
            {
                UpdateStreamStatistics(frame.Bytes, frame.CaptureEncodeMs);
            }
        }
        finally { frame.Dispose(); }
    }

    private void QueueMouse(string kind, Forms.MouseEventArgs e, TaskCompletionSource<bool>? applied = null)
    {
        if (!CanSendInput() || geometry == null) { applied?.TrySetResult(false); return; }
        var point = geometry.MapLetterbox(screen.Width, screen.Height, e.X, e.Y);
        if (point == null) { applied?.TrySetResult(false); if (kind == "up") QueueInput(new { kind = "release" }); return; }
        if (client is { Connection.IsAndroid: true, ScreenRoute: "Direct WAN" })
        {
            phoneInteractionUntil = Environment.TickCount64 + 2_000;
            nextPhoneInputKeepAlive = Environment.TickCount64 + 40;
        }
        QueueInput(new { kind, x = point.Value.X, y = point.Value.Y, layoutId = geometry.LayoutId, button = e.Button == Forms.MouseButtons.Right ? "right" : e.Button == Forms.MouseButtons.Middle ? "middle" : "left", delta = e.Delta, sharedPointer = true, pointerName = CursorUserName.Current }, applied);
    }

    private async Task RefreshSharedCursorAsync()
    {
        if (client?.Connection.IsAndroid == true && Environment.TickCount64 < nextPhoneInputKeepAlive &&
            (phoneInteractionUntil != 0 || client.ScreenRoute != "Direct WAN" || client.ActiveRoute != "Direct WAN")) return;
        if (client?.Connection.IsAndroid != true) screen.RefreshCursor();
        if (!CanSendFocusedInput() || liveStream == null || geometry == null || inputState.Suspended)
        { screen.UpdateCursor(null, null); return; }
        if (cursorPolling || client is not { } target) return;
        int generation = sessionGeneration; string layout = geometry.LayoutId;
        cursorPolling = true;
        try
        {
            // Taper after a gesture so a short reading pause doesn't cold-start the cellular link.
            if (target.Connection.IsAndroid)
            {
                long now = Environment.TickCount64;
                bool direct = target.ScreenRoute == "Direct WAN" && target.ActiveRoute == "Direct WAN";
                if (direct && phoneInteractionUntil == 0) phoneInteractionUntil = now;
                int interval = PhoneKeepAliveMs(direct, now - phoneInteractionUntil);
                // A gesture may advance the next poll but must not undo congestion backoff.
                if (interval < 15_000 && now < phoneKeepAliveBackoffUntil.GetValueOrDefault()) return;
                nextPhoneInputKeepAlive = now + interval;
                if (interval == 15_000) screen.UpdateCursor(null, null);
                var stream = liveStream;
                await target.SendInputAsync(new { kind = "keepAlive" }, seconds: 3);
                // Opening the input channel can take several round trips on a healthy link.
                if (direct && generation == sessionGeneration && ReferenceEquals(target, client) && ReferenceEquals(stream, liveStream))
                    phoneKeepAliveBackoffUntil = phoneKeepAliveBackoffUntil == null ? 0 : PhoneKeepAliveBackoffUntil(interval, now, Environment.TickCount64);
                return;
            }
            var data = RemoteClient.Require(await target.SendInputAsync(new { kind = "pointer", layoutId = layout }, seconds: 3));
            if (generation == sessionGeneration && ReferenceEquals(target, client) && liveStream != null && geometry?.LayoutId == layout && CanSendFocusedInput())
                screen.UpdateCursor(CursorNames.Apply(target.Connection.Fingerprint, data.TryGetProperty("cursor", out var cursor) ? cursor.Deserialize<CursorPosition>(Json.Options) : null), geometry);
        }
        catch { screen.UpdateCursor(null, null); }
        finally { cursorPolling = false; }
    }

    internal static int PhoneKeepAliveMs(bool direct, long sinceBurst) =>
        !direct || sinceBurst >= 30_000 ? 15_000 : sinceBurst < 0 ? 40 : 250;

    internal static long PhoneKeepAliveBackoffUntil(int interval, long sent, long received) =>
        interval < 15_000 && received - sent >= 200 ? received + 3_000 : 0;

    private void RefreshPowerHold()
    {
        bool agentSessionRequiresHold = agent is { } activeAgent &&
            PowerHoldPolicy.ShouldHoldForAgent(activeAgent.Session);
        bool shouldHold = supportSession || agentSessionRequiresHold;
        if (!shouldHold)
        {
            powerHold?.Dispose();
            powerHold = null;
            return;
        }

        if (powerHold != null) return;
        try { powerHold = PowerHold.Acquire(); }
        catch (Exception ex)
        {
            // The session remains visible, but the Sleep row stays Active so
            // the UI does not claim a Windows power request that failed.
            agentLog.SetText("Unable to prevent system sleep: " + ex.Message);
        }
    }

    private void QueueFocusedText()
    {
        if (string.IsNullOrEmpty(remoteText.Text) || !CanSendFocusedInput()) return;
        QueueInput(new { kind = "text", text = remoteText.Text });
    }

    private bool phoneInputAllowed = true;

    private bool CanSendFocusedInput() => rolePages.SelectedIndex == 1 && !clientUpdateBusy && (!powerBusy || selectingSignInField) &&
        phoneInputAllowed &&
        supportSession && heartbeatHealthy && !trayVisible && liveFrameFresh && client is { DesktopReady: true, ScreenSwitchingDesktop: false };

    private bool CanSendInput() => CanSendFocusedInput() &&
        inputState.CanSend(true, true, screen.ContainsFocus && Forms.Form.ActiveForm == this);

    private void RefreshInputStatus()
    {
        RefreshChatAccess();
        inputStatus.SetText(() => !supportSession ? UiText.ConnectToControl : clientUpdateBusy ? UiText.Synchronizing : !inputState.Enabled || TransitionVisible ? UiText.ViewOnly : !heartbeatHealthy ? UiText.ControlAwaitingConnection : inputBlockMessage ?? (inputState.Suspended ? UiText.RestoringControl : !liveFrameFresh ? UiText.WaitingFreshFrame : ""));
        RefreshViewerInput();
    }

    private string StreamStatusWithRoute(string status) => client?.ScreenRoute is { Length: > 0 } route
        ? route + " · " + status
        : status;

    private void QueueInput(object value, TaskCompletionSource<bool>? applied = null)
    {
        RemoteClient? target = client;
        if (target == null || !supportSession) { applied?.TrySetResult(false); return; }
        string kind = Json.Element(value).Str("kind");
        if (kind is not ("move" or "pointerLeave" or "keepAlive" or "release")) { viewerFrame = null; StopChatTask(); }
        if ((clientUpdateBusy || powerBusy && !selectingSignInField) && kind != "release") { applied?.TrySetResult(false); return; }
        if (kind == "release") { ReleaseHeldInputForCurrentSession(); return; }
        if (target.ScreenSwitchingDesktop || !target.DesktopReady) { applied?.TrySetResult(false); return; }
        if (!inputQueue.TryWrite(kind, new QueuedInput(target, sessionGeneration, value, applied)))
        {
            applied?.TrySetResult(false);
            inputState.Suspend();
            inputStatus.SetText(() => UiText.InputQueueFull);
            BeginInputRecovery();
        }
    }

    /// <summary>
    /// Invalidates queued input before a role, target, or session change. Every
    /// queued item retains its original client and generation, so a delayed
    /// dequeue can never be sent to a newly selected target.
    /// </summary>
    private void InvalidateInputSession(bool releaseInput = true)
    {
        CloseChat();
        keyboardCapture?.Reset();
        clipboardLifetime?.Cancel(); localClipboard?.Pause();
        RemoteClient? oldClient = client;
        bool hadInputSession = supportSession || liveStream != null;
        sessionGeneration++;
        if (releaseInput && hadInputSession && oldClient != null) _ = ReleaseHeldInputAsync(oldClient);
    }

    private async Task ReleaseHeldInputAsync(RemoteClient target)
    {
        try
        {
            RemoteClient.Require(await target.SendInputAsync(new { kind = "release" }, seconds: 5));
        }
        catch
        {
            // Release is best effort when the peer has already disconnected;
            // AgentServer also releases native input during its grace period.
        }
    }

    private void ReleaseHeldInputForCurrentSession()
    {
        keyboardCapture?.Reset();
        if (supportSession && client is { } target)
            inputQueue.Reset(new QueuedInput(target, sessionGeneration, new { kind = "release" }));
    }

    private void BeginInputRecovery()
    {
        if (!inputState.Suspended)
        {
            inputRecoveryTimer.Stop();
            return;
        }

        if (!supportSession || client == null || !heartbeatHealthy || client.SignInDesktopInput && !liveFrameFresh)
        {
            inputRecoveryTimer.Stop();
            return;
        }

        // A failed release must wait for the recovery tick. Requeuing it synchronously can starve the UI.
        if (!inputRecoveryTimer.Enabled) ReleaseHeldInputForCurrentSession();
        inputRecoveryTimer.Start();
    }

    private void RetryInputRecovery()
    {
        if (!supportSession || client == null || !inputState.Suspended || !heartbeatHealthy || client.SignInDesktopInput && !liveFrameFresh)
        {
            inputRecoveryTimer.Stop();
            return;
        }

        ReleaseHeldInputForCurrentSession();
    }

    private async Task EndSessionBestEffortAsync(RemoteClient target)
    {
        if (target.Connection.Token.Length == 0) return;
        try { await target.EndSessionAsync(CancellationToken.None); } catch { }
        if (ReferenceEquals(client, target))
        {
            client = null;
            powerHold?.Dispose(); powerHold = null;
        }
    }

    // The input stream preserves order. Waiting for the press reply stretches short clicks into holds.
    internal static bool CanPipelineInput(string kind) => kind is "move" or "down" or "up";

    private async Task PumpInputAsync()
    {
        var inFlight = new Queue<Task>();
        int confirmedPointerGeneration = -1;
        static bool PairClicks(QueuedInput item) => !item.Client.Connection.IsAndroid && !item.SignInDesktop;
        await foreach (QueuedInput item in inputQueue.ReadAllAsync(PairClicks))
        {
            string kind = Json.Element(item.Payload).Str("kind");
            var batch = new List<QueuedInput> { item };
            if (kind is not ("release" or "secureAttention"))
                batch.AddRange(inputQueue.TakePending(kind == "down" && PairClicks(item) ? 1 : 15,
                    next => next.Generation == item.Generation && next.InputEpoch == item.InputEpoch && next.SignInDesktop == item.SignInDesktop &&
                    ReferenceEquals(next.Client, item.Client) && (!PairClicks(next) || Json.Element(next.Payload).Str("kind") != "down")));
            bool pipeline = batch.All(value => CanPipelineInput(Json.Element(value.Payload).Str("kind")));
            if (!pipeline) { await Task.WhenAll(inFlight); inFlight.Clear(); }
            while (inFlight.TryPeek(out var completed) && completed.IsCompleted) { await inFlight.Dequeue(); }
            var sent = SendAsync(batch);
            if (pipeline) { inFlight.Enqueue(sent); if (inFlight.Count >= 4) await inFlight.Dequeue(); }
            else await sent;
        }
        await Task.WhenAll(inFlight);

        async Task SendAsync(List<QueuedInput> batch)
        {
            var item = batch[0];
            RemoteClient target = item.Client;
            bool release = Json.Element(item.Payload).Str("kind") == "release";
            if (!supportSession || item.Generation != sessionGeneration || !ReferenceEquals(target, client) ||
                item.InputEpoch != target.InputEpoch || target.ScreenSwitchingDesktop || !target.DesktopReady || !release && inputState.Suspended)
            { foreach (var queued in batch) queued.Applied?.TrySetResult(false); return; }
            try
            {
                object payload = batch.Count == 1 ? item.Payload : new { kind = "batch", events = batch.Select(value => value.Payload).ToArray() };
                var reply = RemoteClient.Require(await target.SendInputAsync(payload, fromSignInDesktop: item.SignInDesktop));
                bool applied = !reply.TryGetProperty("applied", out var accepted) || accepted.ValueKind != JsonValueKind.False;
                if (item.Generation == sessionGeneration && (confirmedPointerGeneration != item.Generation || !applied) &&
                    batch.Any(q => Json.Element(q.Payload).Str("kind") == "down"))
                {
                    if (applied) confirmedPointerGeneration = item.Generation;
                    diagnostics.Record(applied ? "pointer_accepted" : "pointer_declined", DiagnosticContext());
                }
                foreach (var queued in batch) queued.Applied?.TrySetResult(applied);
                if (!release) inputBlockMessage = null;
                if (release && item.Generation == sessionGeneration && ReferenceEquals(target, client))
                {
                    inputState.Released();
                    inputRecoveryTimer.Stop();
                    RefreshInputStatus();
                }
            }
            catch (Exception ex)
            {
                foreach (var queued in batch) queued.Applied?.TrySetResult(false);
                if (item.Generation != sessionGeneration || !ReferenceEquals(target, client)) return;
                RecordIncident("input_failed", ex);
                inputState.Suspend();
                RefreshChatAccess();
                if (ex is RemoteOperationException { Code: "input_blocked" }) inputBlockMessage = ex.Message;
                inputStatus.SetText(() => ex is RemoteOperationException { Code: "input_blocked" } ? ex.Message : UiText.RestoringControl);
                output.SetText(() => UiText.InputInterruptedPrefix + ex.Message);
                BeginInputRecovery();
            }
        }
    }

    private async Task RefreshResourcesAsync(bool automatic = false)
    {
        if (resourcesLoading || !DesktopToolsAvailable) return;
        resourcesLoading = true; RefreshControllerControls();
        int generation = sessionGeneration; RemoteClient? target = client;
        try
        {
            RequireClient();
            if (!automatic) { resourceState.SetText(() => UiText.Measuring); volumeSummary.SetText(() => UiText.VolumesMeasuring); }
            var samples = await Task.WhenAll(target!.CallAsync("processes", seconds: 30), target.CallAsync("system", seconds: 30));
            if (generation != sessionGeneration || !ReferenceEquals(target, client)) return;
            var data = RemoteClient.Require(samples[0]); var system = RemoteClient.Require(samples[1]);
            int? selected = processList.SelectedItems.Count > 0 && processList.SelectedItems[0].Tag is ProcessSortRow row ? row.Pid : null;
            processRows.Clear();
            foreach (var p in data.GetProperty("processes").EnumerateArray()) processRows.Add(new ProcessSortRow(p.Int("pid"), p.Str("name", UiText.Unavailable), NullableDouble(p, "cpuPercentTotalMachine"), NullableLong(p, "workingSetBytes"), NullableBool(p, "responding"), p.Str("window"), NullableDate(p, "startUtc")));
            lastMeasurementUtc = NullableDate(data, "sampleEndUtc") ?? DateTimeOffset.UtcNow;
            if (controllerPages.SelectedIndex == 2 && Visible && WindowState != Forms.FormWindowState.Minimized) RenderProcesses(selected);
            var cpu = NullableDouble(system, "cpuPercentTotalMachine"); cpuSummary.SetText(() => cpu is { } c ? $"{c:F1} %" : UiText.Unavailable);
            long? total = NullableLong(system, "physicalMemoryTotalBytes"), available = NullableLong(system, "physicalMemoryAvailableBytes");
            ramSummary.SetText(() => total is > 0 && available is >= 0 ? FormatBytes(total.Value - available.Value) : UiText.Unavailable);
            UpdateResourceCharts(system);
            processSummary.SetText(processRows.Count.ToString("N0")); resourceMeasuredAt.SetText(lastMeasurementUtc.Value.ToLocalTime().ToString("T"));
            volumeSummary.SetText(() => FormatVolumes(system)); resourceState.SetText(() => UiText.MeasurementComplete);
            if (!automatic) SetFooterDetail(() => UiText.Format(UiText.MeasuredAtTime, resourceMeasuredAt.Text));
            RefreshFooter();
        }
        catch (Exception ex) { if (generation != sessionGeneration) return; headerCharts.SetStale(); fullScreenCharts.SetStale(); resourceState.SetText(() => UiText.MeasurementUnavailable); if (!automatic) { SetFooterMessage(() => UiText.ResourcesUnavailable); footerDetail = ex.Message; RefreshFooter(); } }
        finally { resourcesLoading = false; RefreshControllerControls(); }
    }

    private void RenderProcesses(int? selectedPid = null)
    {
        int? topPid = (processList.TopItem?.Tag as ProcessSortRow)?.Pid;
        SetSortIndicator(processList, (int)processSort.Column, processSort.Descending);
        int? keep = selectedPid ?? (processList.SelectedItems.Count > 0 && processList.SelectedItems[0].Tag is ProcessSortRow selectedRow ? selectedRow.Pid : null);
        var existing = processList.Items.Cast<Forms.ListViewItem>().ToDictionary(item => ((ProcessSortRow)item.Tag!).Pid);
        var sorted = UiSorting.SortProcesses(processRows, processSort).ToArray();
        var pids = sorted.Select(row => row.Pid).ToHashSet();
        processList.BeginUpdate();
        try
        {
            foreach (var item in existing.Values.Where(item => !pids.Contains(((ProcessSortRow)item.Tag!).Pid))) processList.Items.Remove(item);
            for (int index = 0; index < sorted.Length; index++)
            {
                var row = sorted[index];
                if (!existing.TryGetValue(row.Pid, out var item)) item = new Forms.ListViewItem(new string[6]);
                string[] cells = [row.Pid.ToString(), row.Name, row.CpuPercentTotalMachine is { } cpu ? cpu.ToString("F1") : "—",
                    row.WorkingSetBytes is { } bytes ? (bytes / 1048576d).ToString("F1") : "—",
                    row.Responding is null ? "—" : row.Responding.Value ? UiText.Yes : UiText.NotResponding,
                    string.IsNullOrWhiteSpace(row.Window) ? "—" : row.Window];
                for (int column = 0; column < cells.Length; column++)
                    if (item.SubItems[column].Text != cells[column]) item.SubItems[column].Text = cells[column];
                item.Tag = row;
                if (item.Index != index) { if (item.ListView != null) processList.Items.Remove(item); processList.Items.Insert(index, item); }
                item.Selected = keep == row.Pid;
            }
        }
        finally { processList.EndUpdate(); }
        if (topPid.HasValue && processList.Items.Cast<Forms.ListViewItem>().FirstOrDefault(item => (item.Tag as ProcessSortRow)?.Pid == topPid) is { } top) processList.TopItem = top;
    }

    private async Task OpenRemoteFolderAsync(string path)
    {
        if (filesLoading || fileTransferLifetime != null) return;
        currentDirectory = path; fileDirectoryLoaded = false; fileList.SelectedIndices.Clear();
        remotePath.SetText(""); fileDirectory.SetText(path);
        await BrowseFilesAsync();
    }

    private async Task BrowseFilesAsync()
    {
        if (filesLoading || !DesktopToolsAvailable) return;
        filesLoading = true; RefreshControllerControls();
        int generation = sessionGeneration; RemoteClient? target = client; string directory = currentDirectory;
        try
        {
            RequireClient(); fileState.SetText(() => UiText.Loading);
            string resolvedDirectory = directory;
            if (!Path.IsPathFullyQualified(directory))
            {
                var status = RemoteClient.Require(await target!.CallAsync("status", seconds: 15));
                if (generation != sessionGeneration || !ReferenceEquals(target, client)) return;
                resolvedDirectory = string.IsNullOrWhiteSpace(directory) ? status.Str("workspace") : Path.GetFullPath(Path.Combine(status.Str("workspace"), directory));
            }
            var data = RemoteClient.Require(await target!.CallAsync("files", new { path = directory }, seconds: 30));
            if (generation != sessionGeneration || !ReferenceEquals(target, client) || directory != currentDirectory) return;
            currentDirectory = resolvedDirectory; fileDirectoryLoaded = true; fileRows.Clear();
            foreach (var entry in data.EnumerateArray()) fileRows.Add(new FileSortRow(entry.Str("name"), entry.TryGetProperty("directory", out var d) && d.GetBoolean(), NullableLong(entry, "size"), NullableDate(entry, "modifiedUtc"), entry.Str("path")));
            RenderFiles(); fileState.SetText(() => fileRows.Count == 0 ? UiText.EmptyFolder : UiText.Format(UiText.ItemCount, fileRows.Count)); fileDirectory.SetText(currentDirectory); SetFooterDetail(() => UiText.Format(UiText.FilesItemCount, fileRows.Count)); RefreshFooter();
        }
        catch (Exception ex) { if (generation != sessionGeneration || directory != currentDirectory) return; fileDirectoryLoaded = false; fileRows.Clear(); fileList.Items.Clear(); remotePath.SetText(""); fileState.SetText(() => UiText.CannotReadCheckPath); SetFooterMessage(() => UiText.CannotReadFolder); footerDetail = ex.Message; RefreshFooter(); }
        finally { filesLoading = false; RefreshControllerControls(); }
    }

    private string[] SelectedFilePaths() =>
        fileList.SelectedItems.Cast<Forms.ListViewItem>().Select(item => ((FileSortRow)item.Tag!).Path).ToArray();

    private void RenderFiles()
    {
        SetSortIndicator(fileList, (int)fileSort.Column, fileSort.Descending);
        var keep = SelectedFilePaths().ToHashSet(StringComparer.OrdinalIgnoreCase);
        fileList.BeginUpdate(); fileList.Items.Clear();
        foreach (var row in UiSorting.SortFiles(fileRows, fileSort))
        {
            var item = new Forms.ListViewItem(row.Name) { Tag = row, Selected = keep.Contains(row.Path) };
            item.SubItems.Add(row.IsDirectory ? UiText.Folder : UiText.File);
            item.SubItems.Add(row.SizeBytes is { } bytes ? FormatBytes(bytes) : "—");
            item.SubItems.Add(row.ModifiedUtc is { } date ? date.ToLocalTime().ToString("g") : "—");
            fileList.Items.Add(item);
        }
        fileList.EndUpdate();
    }

    private static void SetSortIndicator(Forms.ListView table, int selectedColumn, bool descending)
    {
        for (int index = 0; index < table.Columns.Count; index++)
        {
            var column = table.Columns[index];
            column.Text = LiveText.Caption(column) + (index == selectedColumn ? descending ? "  ▼" : "  ▲" : "");
        }
    }

    private async Task ExecuteSelectedAsync()
    {
        if (operations.SelectedItem is not string op) return;
        try
        {
            var args = WorkspacePresentation.DiagnosticArguments(arguments.Text, WorkspacePresentation.UsesPid(Templates[op]) ? (int)pid.Value : null);
            await ExecuteAsync(op, args);
        }
        catch (JsonException ex) { diagnosticState.SetText(() => UiText.InvalidJsonArguments); output.SetText(ex.Message); RefreshFooter(); }
    }

    public async Task ExecuteAsync(string op, object args) => await ExecuteAsync(op, Json.Element(args));

    private async Task ExecuteAsync(string op, JsonElement args)
    {
        if (action != null) { diagnosticState.SetText(() => UiText.ActionAlreadyRunning); return; }
        int generation = sessionGeneration;
        RemoteClient? target = client;
        try
        {
            RequireClient(); using var cts = new CancellationTokenSource(); action = cts; operationId = Guid.NewGuid().ToString(); diagnosticState.SetText(() => UiText.Running); output.SetText(""); RefreshControllerControls(); RefreshFooter();
            var reply = await target!.CallAsync(op, args, cts.Token, operationId, 120);
            if (generation != sessionGeneration || !ReferenceEquals(target, client)) return;
            output.SetText(Pretty(reply)); RemoteClient.Require(reply); diagnosticState.SetText(() => UiText.CompletedPrefix + DateTime.Now.ToString("T"));
        }
        catch (OperationCanceledException) { if (generation == sessionGeneration) { diagnosticState.SetText(() => UiText.ActionCancelled); output.SetText(() => UiText.ExecutionInterrupted); } }
        catch (Exception ex) { if (generation == sessionGeneration) { diagnosticState.SetText(() => UiText.ActionFailedSeeResult); output.SetText(Pretty(new { ok = false, message = ex.Message })); } }
        finally { action = null; operationId = null; RefreshControllerControls(); RefreshFooter(); }
    }

    private async Task CancelActionAsync()
    {
        action?.Cancel();
        string? id = operationId;
        if (client != null && !string.IsNullOrWhiteSpace(id))
            try { await client.CallAsync("cancel", new { id }, seconds: 5); } catch { }
    }

    private async Task UploadFileAsync()
    {
        if (fileTransferLifetime != null || !fileDirectoryLoaded) return;
        int generation = sessionGeneration;
        using var dialog = new Forms.OpenFileDialog { Multiselect = true }; if (dialog.ShowDialog() != Forms.DialogResult.OK) return;
        if (generation == sessionGeneration) await EnqueueCopyAsync(dialog.FileNames, currentDirectory);
    }

    private async Task UploadFolderAsync()
    {
        if (fileTransferLifetime != null || !fileDirectoryLoaded) return;
        int generation = sessionGeneration;
        using var dialog = new Forms.FolderBrowserDialog(); if (dialog.ShowDialog() != Forms.DialogResult.OK) return;
        if (generation == sessionGeneration) await EnqueueCopyAsync([dialog.SelectedPath], currentDirectory);
    }

    private async Task DownloadFileAsync()
    {
        if (fileTransferLifetime != null || !fileDirectoryLoaded || client is not { } target) return;
        int generation = sessionGeneration;
        var paths = SelectedFilePaths();
        if (paths.Length == 0) { fileState.SetText(() => UiText.SelectFile); return; }
        if (paths.Length == 1 && fileList.SelectedItems[0].Tag is FileSortRow { IsDirectory: false })
        {
            using var save = new Forms.SaveFileDialog { FileName = Path.GetFileName(paths[0]) };
            if (save.ShowDialog(this) != Forms.DialogResult.OK || generation != sessionGeneration || !ReferenceEquals(target, client)) return;
            bool overwrite = File.Exists(save.FileName);
            await TransferFileAsync(save.FileName, (remote, ct, progress) => remote.DownloadAsync(paths[0], save.FileName, ct, progress, overwrite), download: true);
            return;
        }
        using var folder = new Forms.FolderBrowserDialog();
        if (folder.ShowDialog(this) != Forms.DialogResult.OK || generation != sessionGeneration || !ReferenceEquals(target, client)) return;
        await TransferFileAsync(folder.SelectedPath, (remote, ct, progress) => DownloadSelectionAsync(remote, paths, folder.SelectedPath, ct, progress), download: true);
    }

    private async Task TransferFileAsync(string name, Func<RemoteClient, CancellationToken, IProgress<FileTransferProgress>, Task> transfer, bool download = false)
    {
        if (fileTransferLifetime != null) return;
        using var lifetime = new CancellationTokenSource();
        int generation = sessionGeneration;
        bool receivingProgress = true;
        try
        {
            RequireClient(); var target = client!;
            fileTransferLifetime = lifetime; RefreshControllerControls();
            fileTransferProgress.Value = 0; fileTransferProgress.Style = Forms.ProgressBarStyle.Marquee;
            fileTransferStatus.SetText(() => UiText.Format(download ? UiText.DownloadingTo : UiText.UploadingTo, name));
            fileTransferDetails.SetText(() => UiText.PreparingFileTransfer);
            using var display = new TransferProgressDisplay(this, lifetime);
            var progress = new Progress<FileTransferProgress>(value =>
            {
                if (!receivingProgress || generation != sessionGeneration || !ReferenceEquals(fileTransferLifetime, lifetime)) return;
                display.Report(value.TransferredBytes, value.TotalBytes, name);
            });
            await transfer(target, lifetime.Token, progress);
            receivingProgress = false; display.Dispose();
            if (generation == sessionGeneration)
            {
                fileTransferProgress.Style = Forms.ProgressBarStyle.Continuous; fileTransferProgress.Value = 100;
                fileTransferDetails.SetText(() => download ? UiText.DownloadVerified : UiText.UploadVerified);
                await BrowseFilesAsync();
            }
        }
        catch (OperationCanceledException) { if (generation == sessionGeneration) fileTransferDetails.SetText(() => UiText.TransferPaused); }
        catch (Exception ex) { if (generation == sessionGeneration) fileTransferDetails.SetText(ex.Message); }
        finally { receivingProgress = false; if (ReferenceEquals(fileTransferLifetime, lifetime)) { fileTransferLifetime = null; fileTransferProgress.Style = Forms.ProgressBarStyle.Continuous; RefreshControllerControls(); } }
    }

    private sealed class ForwardFileProgress(Action<FileTransferProgress> report) : IProgress<FileTransferProgress>
    {
        public void Report(FileTransferProgress value) => report(value);
    }

    private static string FormatTransferEta(TimeSpan eta) => eta.TotalHours >= 1
        ? $"{(int)eta.TotalHours}:{eta.Minutes:00}:{eta.Seconds:00}" : $"{eta.Minutes}:{eta.Seconds:00}";

    private async Task TerminateSupportAsync()
    {
        SessionTerminationTarget target = SelectTerminationTarget(rolePages.SelectedIndex == 0,
            agent != null, client != null && (supportSession || pairingBusy));
        if (target == SessionTerminationTarget.Agent)
        {
            await TerminateAgentSessionAsync();
            return;
        }
        if (target == SessionTerminationTarget.Controller)
            await TerminateControllerSessionAsync();
    }

    private async Task<bool> TerminateAgentSessionAsync(SupportSessionSnapshot? expected = null)
    {
        if (terminating || agent is not { } oldAgent) return false;
        connectionNotice?.Close();
        terminating = true; terminateSession.Enabled = false; roleAgent.Enabled = roleController.Enabled = false;
        SetFooterMessage(() => UiText.EndingSupport); RefreshFooter();
        bool stopped = true;
        suppressTerminationEvent = true;
        try { await oldAgent.TerminateAsync(CancellationToken.None, expected, explicitEnd: true); }
        catch (RemoteOperationException ex) when (ex.Code == "session_changed") { stopped = false; }
        catch (Exception ex) { stopped = false; SetFooterDetail(() => UiText.TargetOfflineExpiration); output.SetText(Pretty(new { ok = false, message = ex.Message })); }
        finally { suppressTerminationEvent = false; }
        if (stopped && ReferenceEquals(agent, oldAgent))
            await RestartAgentAfterSupportEndAsync(oldAgent);
        roleAgent.Enabled = true; roleController.Enabled = isUpdateAdmin;
        terminateSession.Enabled = true; terminating = false;
        RefreshUiState();
        if (stopped)
        {
            SetFooterMessage(() => UiText.WaitingForController); SetFooterDetail(() => UiText.CloseToTray); RefreshFooter();
        }
        return stopped;
    }

    private async Task EndRemoteSupportAsync(RemoteClient target, string reason)
    {
        if (!ReferenceEquals(target, client) || (!supportSession && !pairingBusy) || terminating || quitting) return;
        bool shutdown = reason == "device_shutting_down";
        if (shutdown)
        {
            var connection = target.Connection;
            diagnostics.Record("device_shutting_down", DiagnosticContext());
            RemoteClient.ForgetGrant(root, saved => Safety.Equal(saved.Fingerprint, connection.Fingerprint)
                && Safety.Equal(saved.Token, connection.Token));
            shutdownNotice = (connection.Fingerprint, Environment.TickCount64 + 30_000);
        }
        if (await TerminateControllerSessionAsync(remoteSessionEnded: true) && shutdown && client == null)
            connectionState.SetText(() => UiText.Get("ConnectionRemoteShuttingDown"));
    }

    private async Task<bool> TerminateControllerSessionAsync(bool remoteSessionEnded = false)
    {
        if (terminating || (client == null && !pairingBusy)) return false;
        bool updating = synchronizingAgent || clientUpdateBusy;
        string? forgetRoot = NativeStandby.Installed && !remoteSessionEnded && supportSession &&
            !pairingBusy && !updating && !powerBusy ? root : null;
        powerLifetime?.Cancel();
        terminating = true; operationGeneration++; terminateSession.Enabled = false; roleAgent.Enabled = roleController.Enabled = false;
        SetFooterMessage(() => UiText.EndingSupport); RefreshFooter();
        pairingLifetime?.Cancel(); clientUpdateLifetime?.Cancel(); heartbeatLifetime?.Cancel(); action?.Cancel(); fileTransferLifetime?.Cancel(); resumeViewingOnRestore = false; resumeViewingAfterMinimize = false;
        StopStream(() => UiText.SupportEnded, releaseInput: !remoteSessionEnded);
        if (!remoteSessionEnded) QueueInput(new { kind = "release" });
        RemoteClient? oldClient = client;
        InvalidateInputSession(releaseInput: false); supportSession = false; heartbeatHealthy = false;
        if (!quitting) { SelectRole(1); SelectControllerPage(0); }
        else RefreshControllerControls();
        bool confirmed = true;
        try
        {
            if (oldClient != null && (remoteSessionEnded || oldClient.Connection.IsAndroid))
                _ = CloseControllerChannelsAsync(oldClient, remoteSessionEnded, forgetRoot);
            else if (oldClient != null)
                await EndWindowsSessionAsync(oldClient, updating, forgetRoot);
        }
        catch (Exception ex)
        {
            confirmed = remoteSessionEnded;
            System.Diagnostics.Trace.WriteLine(ex.Message);
        }
        ClearControllerSession();
        roleAgent.Enabled = true; roleController.Enabled = isUpdateAdmin;
        terminateSession.Enabled = true; terminating = false;
        RefreshControllerControls();
        FocusDeviceList(oldClient?.Connection.Fingerprint);
        if (!confirmed) connectionState.SetText(() => UiText.Get("ConnectionEndUnconfirmed"));
        SetFooterMessage(() => confirmed ? UiText.SupportEnded : UiText.Get("ConnectionEndUnconfirmed"));
        SetFooterDetail(() => confirmed ? UiText.SelectPcToRestart : UiText.TargetOfflineExpiration); RefreshFooter();
        return confirmed;
    }

    internal static async Task EndWindowsSessionAsync(RemoteClient target, bool updating, string? forgetRoot = null)
    {
        // session.end releases held input. Only an updater restart needs the full reconnect window.
        using var deadline = new CancellationTokenSource(updating ? Timeout.InfiniteTimeSpan : TimeSpan.FromSeconds(3));
        var ending = target.Connection;
        await target.EndSessionAsync(deadline.Token).WaitAsync(deadline.Token);
        if (!deadline.IsCancellationRequested) ForgetEndedGrant(forgetRoot, ending);
    }

    private static void ForgetEndedGrant(string? forgetRoot, Connection ending)
    {
        // A later pairing may have replaced the saved grant before this reply arrived.
        if (forgetRoot != null && !string.IsNullOrEmpty(ending.Token))
            RemoteClient.ForgetGrant(forgetRoot, saved => Safety.Equal(saved.Fingerprint, ending.Fingerprint)
                && Safety.Equal(saved.Token, ending.Token));
    }

    private static async Task CloseControllerChannelsAsync(RemoteClient target, bool remoteSessionEnded, string? forgetRoot)
    {
        // An offline endpoint must not block the UI while its channels close.
        try
        {
            if (remoteSessionEnded)
                await Task.WhenAll(target.CloseHeartbeatChannelAsync(), target.CloseInputChannelAsync(), target.CloseUpdateChannelAsync()).ConfigureAwait(false);
            else
            {
                using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
                var ending = target.Connection;
                await target.EndSessionAsync(deadline.Token).ConfigureAwait(false);
                if (!deadline.IsCancellationRequested) ForgetEndedGrant(forgetRoot, ending);
            }
        }
        catch (Exception) { /* Unreachable receivers release their own idle sessions. */ }
        finally { target.ClosePhoneWan(); }
    }

    private void ClearControllerSession() => ReplaceControllerClient(null);

    private void ClearControllerDesktop(bool keepTransition = false)
    {
        action?.Cancel();
        ClearFileCopyQueue();
        fileTransferLifetime?.Cancel(); fileTransferLifetime = null; fileDirectoryLoaded = false;
        fileTransferProgress.Style = Forms.ProgressBarStyle.Continuous; fileTransferProgress.Value = 0;
        fileTransferStatus.SetText(() => UiText.FileTransfers); fileTransferDetails.SetText(() => UiText.FileTransferReady);
        geometry = null; inputBlockMessage = null; inputState.Released(); inputRecoveryTimer.Stop();
        processRows.Clear(); fileRows.Clear(); processList.Items.Clear(); fileList.Items.Clear();
        if (!keepTransition) { displayedTransition = null; ClearDisplayedFrame(); }
        currentDirectory = ""; fileDirectory.Clear(); remotePath.SetText("");
        cpuSummary.SetText(ramSummary.SetText(processSummary.SetText(resourceMeasuredAt.SetText("—"))));
        lastMeasurementUtc = null;
        resourceState.SetText(() => ConnectToContinue); fileState.SetText(() => ConnectToContinue); diagnosticState.SetText(() => ConnectToContinue);
        volumeSummary.SetText(() => UiText.NoMeasurementsAvailable); output.SetText(""); remoteText.SetText(""); pid.Value = 0;
    }

    private void ReplaceControllerClient(RemoteClient? replacement)
    {
        SaveSupportHistory();
        ClearControllerDesktop();
        clientUpdateLifetime?.Cancel();
        clientUpdateBusy = false; clientUpToDate = false;
        updateProgressArea.Visible = false;
        // Retain the selected PC identity so reconnect refreshes its invitation.
        client = replacement;
        selectedPeerName.SetText(() => selectedPeer == null ? UiText.NewConnection : DeviceDisplayName(selectedPeer)); selectedPeerAddress.SetText(() => PrivateInternet ? UiText.PrivateConnectInstructions : UiText.EnterRemoteCode);
        code.SetText("");
        powerHold?.Dispose(); powerHold = null;
        streamStatus.SetText(() => replacement != null ? UiText.Reconnecting : UiText.NoActiveConnection);
        connectionState.SetText(() => replacement != null ? UiText.SessionEstablished : PrivateInternet ? UiText.SupportEnded : UiText.SupportEndedNewCode);
        RefreshControllerControls(); RefreshPowerHold();
    }

    internal void RequestQuit()
    {
        if (quitting) return; quitting = true; Close();
    }

    private long idleSince;
    private void ReleaseIdleWorkspace()
    {
        if (!NativeStandby.Installed || presenceView || loopbackOnly || !shown) return;
        bool active = !trayVisible || Visible || LocalBusy || localOperations > 0 || RosterBusy || fleetRefreshing || wakeBusy || powerBusy ||
            changingAdminMaintenance || InstallingUpdate || supportSession || agent?.Session.HasPaired == true ||
            action != null || fileTransferLifetime != null || OwnedForms.Any(f => f.Visible) ||
            agent is { SupportEnabled: true, IsServiceDesktop: false };
        if (CanReleaseWorkspace(ref idleSince, Environment.TickCount64, active, consoleBusy) && !NativeStandby.Busy)
            RequestQuit();
    }

    internal static bool CanReleaseWorkspace(ref long since, long now, bool active, bool checkingConsole)
    {
        if (active) { since = 0; return false; }
        if (since == 0) since = now;
        // The periodic health check may defer exit but must never restart the idle timer.
        return !checkingConsole && now - since >= 10_000;
    }

    internal static bool AllowDesktopLogoff(Forms.CloseReason reason, bool presence, bool serviceDesktop, bool controlling) =>
        reason == Forms.CloseReason.WindowsShutDown && (presence || serviceDesktop) && !controlling;

    private async void MainFormClosing(object? sender, Forms.FormClosingEventArgs e)
    {
        SaveWindowPlacement();
        if (e.CloseReason == Forms.CloseReason.WindowsShutDown && agent is { } powerAgent &&
            (powerAgent.PowerRestartArmed || powerAgent.PowerShutdownArmed))
        {
            diagnostics.PlannedExit(DiagnosticContext()); diagnosticRunStarted = false;
            powerAgent.Dispose(); agent = null; shutdownStarted = true;
            return;
        }
        // Windows may cancel the logoff. Only detach this desktop when FormClosed confirms it.
        if (AllowDesktopLogoff(e.CloseReason, presenceView || machineReceiver, agent is { IsServiceDesktop: true } or { Session.Connected: true }, supportSession || pairingBusy)) return;
        if (shutdownStarted) return;
        if (WindowLifetime.HideToTray(e.CloseReason, quitting))
        {
            e.Cancel = true;
            if (!trayVisible) HideToTray();
            return;
        }
        if (!shutdownStarted)
        {
            e.Cancel = true;
            quitting = true;
            shutdownStarted = true;
            if (await ShutdownAsync()) Close();
            else { quitting = false; shutdownStarted = false; }
            return;
        }
    }

    private void HideToTray()
    {
        visibleListRefresh?.Cancel();
        trayWindowState = WindowState;
        resumeViewingOnRestore = liveStream != null;
        if (resumeViewingOnRestore) StopStream(() => UiText.MinimizedConnected);
        ReleaseHeldInputForCurrentSession();
        trayVisible = true; tray.Visible = true; Hide();
    }

    private void RestoreFromTray()
    {
        // Show normally so WinForms initializes controls before restoring maximization.
        var bounds = RestoreBounds;
        trayVisible = false; WindowState = Forms.FormWindowState.Normal;
        ShowInTaskbar = true; Bounds = bounds; Show(); WindowState = trayWindowState == Forms.FormWindowState.Maximized ? trayWindowState : Forms.FormWindowState.Normal; Activate();
        if (presenceView) RefreshUiState();
        FocusDeviceList();
        if (resumeViewingOnRestore && supportSession && controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
        resumeViewingOnRestore = false;
    }

    internal void ActivateExistingWindow() => PostUi(ShowWorkspace);

    private void ShowWorkspace()
    {
        if (quitting) return;
        if (trayVisible) RestoreFromTray();
        else
        {
            if (WindowState == Forms.FormWindowState.Minimized) WindowState = Forms.FormWindowState.Normal;
            Show(); Activate();
        }
    }

    private void RestoreWindowPlacement()
    {
        WindowPlacement? placement = WindowPlacementStore.Load(root, WindowPlacementStore.WorkingAreas());
        if (placement == null) return;
        StartPosition = Forms.FormStartPosition.Manual;
        Bounds = placement.Bounds;
        if (placement.Maximized) WindowState = Forms.FormWindowState.Maximized;
    }

    private void SaveWindowPlacement()
    {
        if (fullScreenHost != null) { WindowPlacementStore.Save(root, windowedBounds, windowedState == Forms.FormWindowState.Maximized); return; }
        Rectangle bounds = WindowState == Forms.FormWindowState.Normal ? Bounds : RestoreBounds;
        WindowPlacementStore.Save(root, bounds, (trayVisible ? trayWindowState : WindowState) == Forms.FormWindowState.Maximized);
    }

    private async Task<bool> ShutdownAsync()
    {
        bool updating = synchronizingAgent || clientUpdateBusy;
        fullScreenToolbarTimer.Stop();
        cursorTimer.Stop();
        peerActivityTimer.Stop();
        directUpdateTimer.Stop(); directUpdateLifetime?.Cancel();
        powerLifetime?.Cancel();
        renderTimer.Stop(); inputRecoveryTimer.Stop(); discoveryLifetime?.Cancel(); heartbeatLifetime?.Cancel(); pairingLifetime?.Cancel(); clientUpdateLifetime?.Cancel(); fleetLifetime?.Cancel(); liveStream?.Cancel(); action?.Cancel(); fileTransferLifetime?.Cancel();
        // Let each cancelled device send update.release before the controller exits.
        try { await fleetUpdateTask; } catch (Exception) { }
        // A saved connection only pre-fills the controller form. It is not an
        // active outbound session, and must never delay an agent replacement
        // while trying to contact an unrelated (possibly offline) old peer.
        RemoteClient? oldClient = supportSession || pairingBusy ? client : null;
        SaveSupportHistory();
        client = null;
        AgentServer? localAgent = agent;
        sessionGeneration++;
        supportSession = false;
        heartbeatHealthy = false;
        if (oldClient != null && !oldClient.Connection.IsAndroid)
        {
            try { await EndWindowsSessionAsync(oldClient, updating); } catch { }
        }
        else if (oldClient != null)
        {
            await ReleaseHeldInputAsync(oldClient);
            try { await oldClient.EndSessionAsync(CancellationToken.None); } catch { }
        }
        if (localAgent != null)
        {
            suppressTerminationEvent = true;
            try { await localAgent.TerminateAsync(CancellationToken.None); }
            catch (Exception ex)
            {
                suppressTerminationEvent = false;
                SetFooterMessage(() => UiText.AgentStopDelayed);
                footerDetail = ex.Message;
                renderTimer.Start();
                RefreshFooter();
                return false;
            }
            finally { suppressTerminationEvent = false; }
            localAgent.Dispose();
            if (ReferenceEquals(agent, localAgent)) agent = null;
        }
        inputQueue.Complete(); if (agent != null) agent.Dispose(); agent = null; powerHold?.Dispose(); powerHold = null; tray.Visible = false; ClearDisplayedFrame();
        return true;
    }

    private void DisposeResources()
    {
        enrollmentLifetime.Cancel();
        controllerActivity.Dispose();
        CloseChat();
        fullScreenChat.Dispose();
        settingsDialog.Dispose();
        fullScreenToolbarTimer.Dispose();
        cursorTimer.Dispose();
        peerActivityTimer.Dispose();
        directUpdateTimer.Dispose(); directUpdateLifetime?.Cancel();
        agentMaintenance.Dispose();
        keyboardCapture?.Dispose(); resourceRefreshTimer.Dispose();
        powerLifetime?.Cancel();
        if (diagnosticRunStarted) diagnostics.EndRun(DiagnosticContext());
        clipboardLifetime?.Cancel(); localClipboard?.Dispose();
        SupportPlatform.ManagedRelaunchRequested -= OnManagedRelaunchRequested;
        connectionNotice?.Close();
        renderTimer.Dispose(); inputRecoveryTimer.Dispose(); discoveryLifetime?.Dispose(); heartbeatLifetime?.Dispose(); pairingLifetime?.Dispose(); clientUpdateLifetime?.Dispose(); liveStream?.Dispose(); action?.Dispose(); powerHold?.Dispose(); tray.Dispose();
    }

    private void RequireClient() { if (client == null || !supportSession) throw new InvalidOperationException(UiText.ConnectBeforeAction); }
    private int MonitorValue() => monitor.SelectedItem is MonitorChoice choice ? choice.Index : 0;
    private static string FormatPairingCode(string code) => code.Length == 6 ? code[..3] + " " + code[3..] : "— — —";
    private static string FormatDuration(TimeSpan duration) => duration.TotalHours >= 1 ? $"{(int)duration.TotalHours} h {duration.Minutes:00}" : duration.TotalMinutes >= 1 ? $"{duration.Minutes} min" : UiText.JustNow;
    private static string ParentPath(string path) => string.IsNullOrWhiteSpace(path) ? "" : Path.GetDirectoryName(Path.TrimEndingDirectorySeparator(path)) ?? path;
    private static string FormatVolumes(JsonElement system)
    {
        if (!system.TryGetProperty("volumes", out var volumes) || volumes.ValueKind != JsonValueKind.Array) return UiText.VolumesUnavailable;
        var values = volumes.EnumerateArray().Select(volume =>
        {
            string name = volume.Str("name", "?").TrimEnd('\\', '/');
            if (!volume.TryGetProperty("ready", out var ready) || !ready.GetBoolean()) return UiText.Format(UiText.VolumeUnavailable, name);
            long? free = NullableLong(volume, "freeBytes");
            long? total = NullableLong(volume, "totalBytes");
            return free is { } freeBytes && total is { } totalBytes ? UiText.Format(UiText.VolumeSpace, name, FormatBytes(freeBytes), FormatBytes(totalBytes)) : UiText.Format(UiText.VolumeReady, name);
        }).ToArray();
        return values.Length == 0 ? UiText.VolumesUnavailable : UiText.VolumesPrefix + string.Join(" · ", values);
    }
    private static double? NullableDouble(JsonElement value, string name) => value.TryGetProperty(name, out var item) && item.ValueKind == JsonValueKind.Number ? item.GetDouble() : null;
    private static long? NullableLong(JsonElement value, string name) => value.TryGetProperty(name, out var item) && item.ValueKind == JsonValueKind.Number ? item.GetInt64() : null;
    private static bool? NullableBool(JsonElement value, string name) => value.TryGetProperty(name, out var item) ? item.ValueKind == JsonValueKind.Null ? null : item.GetBoolean() : null;
    private static DateTimeOffset? NullableDate(JsonElement value, string name) => value.TryGetProperty(name, out var item) && item.ValueKind == JsonValueKind.String && DateTimeOffset.TryParse(item.GetString(), out var date) ? date : null;
    private static string FormatBytes(long bytes) => bytes < 1024 * 1024 ? UiText.Format(UiText.Kibibytes, bytes / 1024d) : UiText.Format(UiText.Mebibytes, bytes / 1048576d);
    internal static (string Title, string Subtitle) ControllerPagePresentation(int index) => index switch
    {
        0 => (UiText.Connection, UiText.ConnectionSubtitle),
        1 => (UiText.RemoteScreen, UiText.ScreenSubtitle),
        2 => (UiText.Processes, UiText.ProcessesSubtitle),
        3 => (UiText.Files, UiText.FilesSubtitle),
        4 => (UiText.Diagnostics, UiText.DiagnosticsSubtitle),
        _ => (UiText.TakeControl, UiText.ConnectionSubtitle)
    };

    internal static bool ShouldShowTerminateSession(bool onAgent, bool agentIdle, bool agentConnected,
        string? agentState, bool supportSession, bool synchronizingAgent) => onAgent
            ? !agentIdle && (agentConnected || agentState == "reconnecting")
            : supportSession || synchronizingAgent;

    internal static bool IsOngoingUpdate(AgentUpdateProgress progress) => progress.Stage is not ("idle" or "complete");

    internal static bool CanUpdateClient(bool supportSession, bool hasClient, bool pairingBusy, bool clientUpdateBusy, bool terminating, bool clientUpToDate = false) =>
        supportSession && hasClient && !pairingBusy && !clientUpdateBusy && !terminating && !clientUpToDate;

    internal static bool CanUseControllerWorkspace(bool supportSession, bool terminating) => supportSession && !terminating;

    internal static int AvailableControllerPage(int requestedPage, bool supportSession, bool terminating) =>
        requestedPage == 0 || CanUseControllerWorkspace(supportSession, terminating) ? requestedPage : 0;

    internal static bool ShouldPreserveActiveSessionsOnRoleSwitch(
        int currentRole, int targetRole, bool agentRunning, bool controllerSessionActive) =>
        currentRole != targetRole && (agentRunning || controllerSessionActive);

    internal enum SessionTerminationTarget { None, Agent, Controller }

    internal static SessionTerminationTarget SelectTerminationTarget(bool onAgent, bool agentRunning, bool controllerSessionActive) =>
        onAgent ? agentRunning ? SessionTerminationTarget.Agent : SessionTerminationTarget.None :
        controllerSessionActive ? SessionTerminationTarget.Controller : SessionTerminationTarget.None;

    private static ProcessSortColumn ProcessColumn(int index) => index switch { 0 => ProcessSortColumn.Pid, 1 => ProcessSortColumn.Name, 2 => ProcessSortColumn.CpuPercentTotalMachine, 3 => ProcessSortColumn.WorkingSetBytes, 4 => ProcessSortColumn.Responding, _ => ProcessSortColumn.Window };
    private static FileSortColumn FileColumn(int index) => index switch { 0 => FileSortColumn.Name, 1 => FileSortColumn.Type, 2 => FileSortColumn.SizeBytes, _ => FileSortColumn.ModifiedUtc };
    private static string Pretty(object value) => JsonSerializer.Serialize(value, new JsonSerializerOptions(Json.Options) { WriteIndented = true });
    private static void AddSummary(Forms.TableLayoutPanel table, int col, Func<string> title, Forms.Label value)
    {
        var stack = new Forms.TableLayoutPanel { Dock = Forms.DockStyle.Top, AutoSize = true, ColumnCount = 1, RowCount = 2, Margin = new Forms.Padding(0, 0, 12, 0) };
        stack.ColumnStyles.Add(new Forms.ColumnStyle(Forms.SizeType.Percent, 100));
        stack.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize)); stack.RowStyles.Add(new Forms.RowStyle(Forms.SizeType.AutoSize));
        stack.Controls.Add(new WorkspaceLabel { AutoSize = true, ForeColor = SecondaryText, Font = new Font("Segoe UI", 9.5F), Margin = new Forms.Padding(0, 0, 0, 4) }.WithText(title), 0, 0);
        value.Dock = Forms.DockStyle.Top; stack.Controls.Add(value, 0, 1); table.Controls.Add(stack, col, 0);
    }
    private static Forms.Label SummaryValue(string name) => new WorkspaceLabel { Name = name, Text = "—", AutoSize = true, ForeColor = PrimaryText, Font = new Font("Segoe UI", 13, FontStyle.Bold) };
    private static Forms.Label Eyebrow(string text) => new WorkspaceLabel() { Name = "agentEyebrow", Text = text, AutoSize = true, ForeColor = Teal, Font = new Font("Segoe UI", 9.5F, FontStyle.Bold) };
    private static Forms.Label RailCaption(string text) => new() { Text = text, AutoSize = true, ForeColor = RailSecondary, Font = new Font("Segoe UI", 9.5F), Margin = new Forms.Padding(8, 0, 0, 8) };
    private static Forms.Button RailButton(string text, string name) => new WorkspaceButton() { Name = name, Text = text, AccessibleName = text, AutoSize = false, RailStyle = true, Glyph = name == "roleAgent" ? UiGlyph.Give : UiGlyph.Take, Width = 186, Height = 42, Font = new Font("Segoe UI", 11.5f), FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 }, ForeColor = Color.White, BackColor = Rail, TextAlign = ContentAlignment.MiddleLeft, Padding = new Forms.Padding(14, 0, 0, 0), Margin = new Forms.Padding(0, 0, 0, 4), UseMnemonic = false };
    private static Forms.Button RailSubButton(string text, string name) => new WorkspaceButton() { Name = name, Text = text, AccessibleName = text, AutoSize = false, RailStyle = true, Glyph = name switch { "navConnection" => UiGlyph.Link, "navScreen" => UiGlyph.Computer, "navProcesses" => UiGlyph.Processes, "navFiles" => UiGlyph.Folder, "navAdvancedTools" => UiGlyph.Layers, "restartRemotePc" => UiGlyph.Restart, "shutdownRemotePc" => UiGlyph.Wake, "openSettings" => UiGlyph.Settings, _ => UiGlyph.Diagnostics }, Width = 201, Height = 46, Font = new Font("Segoe UI", 11.5f), FlatStyle = Forms.FlatStyle.Flat, FlatAppearance = { BorderSize = 0 }, ForeColor = Color.FromArgb(230, 239, 245), BackColor = Rail, TextAlign = ContentAlignment.MiddleLeft, Padding = new Forms.Padding(14, 0, 0, 0), Margin = new Forms.Padding(0, 0, 0, 3), UseMnemonic = false };
    private static Forms.Button Button(string text, string name, int width = 0, bool primary = false, bool destructive = false) => new WorkspaceButton
    {
        Name = name, Text = text, AccessibleName = text, AutoSize = true, AutoSizeMode = Forms.AutoSizeMode.GrowAndShrink,
        MinimumSize = new Size(width > 0 ? width : 120, 38), Font = new Font("Segoe UI", 10), FlatStyle = Forms.FlatStyle.Flat,
        UseMnemonic = false, Padding = new Forms.Padding(12, 0, 12, 0),
        BackColor = destructive ? DestructiveBack : primary ? Teal : Surface,
        ForeColor = destructive ? DestructiveText : primary ? Color.White : PrimaryText,
        FlatAppearance = { BorderSize = primary ? 0 : 1, BorderColor = destructive ? Color.FromArgb(242, 219, 222) : Divider }
    };
    private static Forms.TextBox TextBox(string name) { var box = new Forms.TextBox { Name = name, AccessibleName = name, BorderStyle = Forms.BorderStyle.FixedSingle, BackColor = Surface, ForeColor = PrimaryText, Font = new Font("Segoe UI", 11) }; box.Enter += (_, _) => box.BackColor = Color.FromArgb(248, 253, 253); box.Leave += (_, _) => box.BackColor = Surface; return box; }
    private static Forms.Label Badge(string text, string name) => new() { Name = name, Text = "●  " + text, AutoSize = true, ForeColor = ConnectedText, BackColor = ConnectedBack, Font = new Font("Segoe UI", 8.5F, FontStyle.Bold), Padding = new Forms.Padding(8, 5, 8, 5), Visible = false };
    internal static Size CalculateAgentScrollExtent(int viewportHeight, int contentHeight, int currentExtentHeight = 0)
    {
        if (viewportHeight <= 0) return Size.Empty;
        if (contentHeight > viewportHeight) return new Size(0, contentHeight);
        // Keep a visible scrollbar through a small DPI-rounding dead band so it cannot flash on and off.
        if (currentExtentHeight > 0 && contentHeight > viewportHeight - 8)
            return new Size(0, viewportHeight + 1);
        return Size.Empty;
    }

    private void UpdateMinimizedViewing()
    {
        if (WindowState == Forms.FormWindowState.Minimized)
        {
            if (liveStream != null) { resumeViewingAfterMinimize = true; StopStream(() => UiText.MinimizedConnected); }
        }
        else if (resumeViewingAfterMinimize && !trayVisible)
        {
            resumeViewingAfterMinimize = false;
            if (supportSession && controllerPages.SelectedIndex == 1) _ = StartStreamAsync();
        }
    }
    private static void UpdateAgentScrollExtent(Forms.Panel host, int height)
    {
        Size extent = CalculateAgentScrollExtent(host.ClientSize.Height, height, host.AutoScrollMinSize.Height);
        if (host.AutoScrollMinSize != extent) host.AutoScrollMinSize = extent;
    }
    internal static Icon LoadApplicationIcon() { using Stream stream = typeof(MainForm).Assembly.GetManifestResourceStream("RemoteDebugger.Assets.RemoteDebugger.ico") ?? throw new InvalidOperationException("The application icon resource is missing."); using var icon = new Icon(stream); return (Icon)icon.Clone(); }
    private void PostUi(Action callback) { if (IsDisposed || !IsHandleCreated) return; try { BeginInvoke(callback); } catch (InvalidOperationException) { } }

    private sealed record QueuedInput(RemoteClient Client, int Generation, object Payload, TaskCompletionSource<bool>? Applied = null)
    {
        public object InputEpoch { get; } = Client.InputEpoch;
        public bool SignInDesktop { get; } = Client.SignInDesktopInput;
    }
    private sealed record MonitorChoice(int Index, Func<string> Name) { public override string ToString() => Name(); }
    public static readonly Dictionary<string, string> Templates = new()
    {
        ["status"] = "{}", ["maintenance.verifyRD"] = "{}", ["maintenance.repairRD"] = "{}",
        ["processes"] = "{}", ["process.info"] = "{\"pid\":1234}", ["start"] = "{\"path\":\"deployments/essai-1/MonApp.exe\",\"arguments\":[]}", ["stop"] = "{\"pid\":1234,\"mode\":\"graceful\"}", ["restart"] = "{\"pid\":1234,\"mode\":\"graceful\",\"arguments\":[]}",
        ["system"] = "{}", ["network"] = "{}", ["events"] = "{\"log\":\"Application\",\"count\":20}", ["services"] = "{}", ["windows"] = "{\"pid\":0}", ["ui.inspect"] = "{\"pid\":1234}", ["ui.click"] = "{\"pid\":1234,\"automationId\":\"saveButton\"}", ["ui.key"] = "{\"pid\":1234,\"key\":\"CTRL+A\"}", ["debug.attach"] = "{\"pid\":1234,\"seconds\":3}", ["debug.dump"] = "{\"pid\":1234}",
        ["files"] = "{}", ["file.info"] = "{\"path\":\"deployments/essai-1/MonApp.exe\"}", ["command"] = "{\"file\":\"whoami.exe\",\"arguments\":[]}", ["maintenance.status"] = "{}", ["history"] = "{}"
    };
}
