using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

#if RD_NATIVE_DESKTOP
internal sealed class AddApplicationForm : NativeMaintenanceDialog
#else
internal sealed class AddApplicationForm : MaintenanceDialog
#endif
{
    internal CatalogEntry? Added { get; private set; }
    private readonly MaintenanceClient client;
#if RD_NATIVE_DESKTOP
    private readonly ApplicationView page = new();
    private WingetResult[] matches = [];
    private WingetResult? SelectedResult => matches.ElementAtOrDefault(page.Index);
#else
    private readonly Forms.TextBox query = new() { BorderStyle = Forms.BorderStyle.None, MaxLength = 100 };
    private readonly Forms.ListBox results = new()
    {
        Name = "packageResults", BackColor = Color.White, ForeColor = Ink, BorderStyle = Forms.BorderStyle.None, IntegralHeight = false, DrawMode = Forms.DrawMode.OwnerDrawFixed
    };
    private readonly Forms.Panel review;
    private readonly WorkspaceLabel title;
    private readonly WorkspaceLabel[] values;
    private WingetResult? SelectedResult => results.SelectedItem as WingetResult;
    private string QueryText => query.Text;
    private void FocusSearch() => query.Focus();
#endif
    private CatalogCandidate? candidate;
    private bool busy;

#if RD_NATIVE_DESKTOP
    internal AddApplicationForm(nint owner, MaintenanceClient client, bool browse)
#else
    internal AddApplicationForm(Forms.Form owner, MaintenanceClient client, bool browse)
#endif
        : base(owner, T("AddTitle"), T("Catalog"), UiGlyph.Package, T("Search"), T("Browse"))
    {
        this.client = client;
#if !RD_NATIVE_DESKTOP
        Name = "addApplicationDialog";
        query.Name = "searchWinGet";
        query.Font = Face(21);
        query.AccessibleName = T("Search");
        query.PlaceholderText = T("SearchHint");
        var field = ConnectionField.Wrap(query, fill: Color.FromArgb(253, 253, 254));
        field.Dock = Forms.DockStyle.None;
        Place(field, 0, 17, 604, 55, Body);
        var search = ActionButton("search", "", 4, 4, 47, 47, parent: field);
        search.Glyph = "\uE721";
        search.AccessibleName = T("Search");
        query.Left = Px(58);
        query.Width = Px(532);
        results.ItemHeight = Px(82);
        results.AccessibleName = T("Search");
        results.DisplayMember = nameof(WingetResult.Name);
        Place(results, 0, 101, 604, 169, Body);
        results.DrawItem += DrawResult;
        review = Place(new Forms.Panel { Visible = false }, 35, 122, 604, 367);
        title = Caption("packageName", "", 0, 10, 603, 52, parent: review);
        title.Font = Face(29, true);
        values = new[] { "AppVersion", "Publisher", "Source", "Installer" }.Select((key, index) =>
        {
            int y = 81 + index * 45;
            Caption(key, T(key), 0, y, 208, 38, parent: review);
            return Caption(key + "Value", "", 212, y, 390, 38, parent: review);
        }).ToArray();
        Place(UiGlyph.Icon("\uE73E", 41, Color.FromArgb(0, 135, 117)), 0, 275, 42, 42, review);
        Caption("verifiedSignature", T("Verified"), 60, 278, 535, 38, parent: review);
        FirstTab.Click += (_, _) => query.Focus();
        SecondTab.Click += (_, _) => Browse();
        search.Click += async (_, _) => await SearchAsync();
        query.TextChanged += (_, _) => { results.Items.Clear(); Primary.Enabled = false; SetStatus(""); };
        query.KeyDown += async (_, e) =>
        {
            if (e.KeyCode == Forms.Keys.Enter) { e.SuppressKeyPress = true; await SearchAsync(); }
            else if (e.KeyCode == Forms.Keys.Down && results.Items.Count > 0) results.Focus();
        };
        results.SelectedIndexChanged += (_, _) => Primary.Enabled = !busy && results.SelectedIndex >= 0;
        results.DoubleClick += (_, _) => { if (Primary.Enabled) Primary.PerformClick(); };
        Primary.Click += async (_, _) => await SubmitSelectionAsync();
        Secondary.Click += (_, _) => { if (candidate != null && !busy) ShowSearch(); };
#endif
        Shown += (_, _) => { if (browse) Browse(); else FocusSearch(); };
        ShowSearch();
    }

    private async Task SubmitSelectionAsync()
    {
        if (candidate != null) await SaveAsync();
        else if (SelectedResult is WingetResult result)
            await ReviewAsync(ct => CatalogSources.DownloadAsync(result, ct));
    }

#if RD_NATIVE_DESKTOP
    protected override async Task<bool> ApplicationEvent(ulong action)
    {
        if (busy || Lifetime.IsCancellationRequested) return false;
        if (action == 6 && CanSubmit) { await SubmitSelectionAsync(); return true; }
        if (candidate != null)
        {
            if (action != 9) return false;
            ShowSearch();
            return true;
        }
        switch (action)
        {
            case 3: FocusSearch(); return true;
            case 4: Browse(); return true;
            case 7: await SearchAsync(); return true;
            case 8: SetResults([]); SetStatus(""); return true;
        }
        uint kind = unchecked((uint)action);
        if (kind is not (5 or 10) || (action >> 32) >= (uint)matches.Length) return false;
        page.Index = (int)(action >> 32);
        CanSubmit = true;
        Present();
        if (kind == 10 && CanSubmit) await SubmitSelectionAsync();
        return true;
    }
#else
    private void DrawResult(object? sender, Forms.DrawItemEventArgs e)
    {
        if (e.Index < 0 || e.Index >= results.Items.Count || results.Items[e.Index] is not WingetResult result) return;
        bool selected = e.State.HasFlag(Forms.DrawItemState.Selected);
        using var background = new SolidBrush(AppTheme.Background(Color.White));
        e.Graphics.FillRectangle(background, e.Bounds);
        if (selected)
        {
            using var brush = new SolidBrush(AppTheme.Dark ? Color.FromArgb(21, 71, 79) : Color.FromArgb(215, 244, 246));
            using var outline = ControlRegions.RoundedPath(e.Bounds, Px(6));
            e.Graphics.FillPath(brush, outline);
        }
        const Forms.TextFormatFlags flags = Forms.TextFormatFlags.SingleLine | Forms.TextFormatFlags.NoPadding |
            Forms.TextFormatFlags.NoPrefix | Forms.TextFormatFlags.VerticalCenter | Forms.TextFormatFlags.EndEllipsis;
        int w = e.Bounds.Width - Px(40), y = e.Bounds.Y + Px(7);
        using var strong = Face(22, true);
        using var sub = Face(19.5f);
        Forms.TextRenderer.DrawText(e.Graphics, result.Name, strong, new Rectangle(Px(20), y, w - Px(152), Px(34)), AppTheme.Ink(Ink), flags);
        Forms.TextRenderer.DrawText(e.Graphics, result.Version, sub, new Rectangle(Px(20) + w - Px(148), y, Px(148), Px(34)), AppTheme.Ink(Ink), flags | Forms.TextFormatFlags.Right);
        Forms.TextRenderer.DrawText(e.Graphics, result.Id, sub, new Rectangle(Px(20), y + Px(33), w, Px(32)), AppTheme.Ink(Muted), flags);
    }
#endif

    private void SetResults(WingetResult[] entries)
    {
#if RD_NATIVE_DESKTOP
        matches = entries;
        page.Rows = Array.ConvertAll(entries, row => new ResultRow(row.Name, row.Id, row.Version));
        page.Index = entries.Length > 0 ? 0 : -1;
        CanSubmit = !busy && page.Index >= 0;
#else
        results.Items.Clear();
        results.Items.AddRange(entries);
        if (entries.Length > 0) results.SelectedIndex = 0;
#endif
    }

    private void ShowSearch()
    {
        candidate?.Dispose();
        candidate = null;
#if RD_NATIVE_DESKTOP
        page.Review = null;
        page.Secondary = UiText.Cancel;
        SetPage(page, T("PerUser"), T("Review"));
        CanSubmit = page.Index >= 0;
#else
        review.Visible = false;
        Body.Visible = true;
        SetTabsVisible(true);
        SelectTab(false);
        Hint.Text = T("PerUser");
        Secondary.Text = UiText.Cancel;
        Secondary.DialogResult = Forms.DialogResult.Cancel;
        Primary.Text = T("Review");
        Primary.Enabled = results.SelectedIndex >= 0;
#endif
        SetStatus("");
        FocusSearch();
    }

    private void ShowReview(CatalogEntry entry)
    {
        string source = entry.Source == "winget" ? "WinGet" : T("File");
        string installer = entry.Kind switch { "inno" => "Inno Setup", "msi" => "Windows Installer (MSI)",
            "msix" => "MSIX", "nsis" => "NSIS", _ => "—" };
        string publisherTip = entry.Publisher + Environment.NewLine + entry.PublisherSha256;
        string? sourceTip = entry.Source == "winget" ? entry.WingetId : Path.GetFileName(candidate?.FileName);
        string titleTip = entry.Name + Environment.NewLine + entry.Sha256;
#if RD_NATIVE_DESKTOP
        page.Review = new(entry.Name, [T("AppVersion"), T("Publisher"), T("Source"), T("Installer")],
            [entry.Version, entry.Publisher, source, installer], T("Verified"), titleTip, publisherTip, sourceTip ?? "");
        page.Secondary = T("Back");
        SetPage(page, T("ReviewHint"), T("Add"));
#else
        Body.Visible = false;
        SetTabsVisible(false);
        title.Text = entry.Name;
        values[0].Text = entry.Version;
        values[1].Text = entry.Publisher;
        values[2].Text = source;
        values[3].Text = installer;
        Tips.SetToolTip(values[1], publisherTip);
        Tips.SetToolTip(values[2], sourceTip);
        Tips.SetToolTip(title, titleTip);
        Hint.Text = T("ReviewHint");
        review.Visible = true;
        Secondary.Text = T("Back");
        Secondary.DialogResult = Forms.DialogResult.None;
        Primary.Text = T("Add");
#endif
        SetStatus("");
    }

    private async void Browse()
    {
        if (busy) return;
        SelectTab(true);
        if (Lifetime.IsCancellationRequested) return;
#if RD_NATIVE_DESKTOP
        if (PickInstaller() is { } path) await ReviewAsync(ct => CatalogSources.InspectAsync(path, ct));
#else
        using var picker = new Forms.OpenFileDialog
        {
            Title = T("Browse"), Filter = T("Installer") + "|*.exe;*.msi;*.msix", CheckFileExists = true, RestoreDirectory = true
        };
        if (picker.ShowDialog(this) == Forms.DialogResult.OK) await ReviewAsync(ct => CatalogSources.InspectAsync(picker.FileName, ct));
#endif
        if (!IsDisposed && candidate == null) SelectTab(false);
    }

    private void SetBusy(bool value)
    {
        busy = value;
#if RD_NATIVE_DESKTOP
        CanSubmit = !value && (candidate != null || page.Index >= 0);
        SetBusyState(value);
#else
        FirstTab.Enabled = SecondTab.Enabled = Body.Enabled = !value;
        Secondary.Enabled = !value || candidate == null;
        Primary.Enabled = !value && (candidate != null || results.SelectedIndex >= 0);
#endif
    }

    private async Task SearchAsync()
    {
        string term = QueryText.Trim();
        if (busy || term.Length < 2) return;
        var ct = Lifetime.Token;
        SetBusy(true);
        SetResults([]);
        SetStatus(T("Searching"));
        if (ct.IsCancellationRequested) return;
        try
        {
            var matches = await CatalogSources.SearchAsync(term, ct);
            if (ct.IsCancellationRequested) return;
            SetResults(matches);
            SetStatus(matches.Length == 0 ? T("NoResults") : "");
        }
        catch (Exception ex) { if (!ct.IsCancellationRequested) SetStatus(T("Unavailable"), true, detail: ex.Message); }
        finally { if (!ct.IsCancellationRequested) { SetBusy(false); FocusSearch(); } }
    }

    private async Task ReviewAsync(Func<CancellationToken, Task<CatalogCandidate>> inspect)
    {
        if (busy) return;
        var ct = Lifetime.Token;
        SetBusy(true);
        SetStatus(T("Checking"));
        if (ct.IsCancellationRequested) return;
        try
        {
            var result = await inspect(ct);
            if (ct.IsCancellationRequested) { result.Dispose(); return; }
            candidate = result;
            ShowReview(result.Entry);
        }
        catch (Exception ex) { if (!ct.IsCancellationRequested) SetStatus(T("Rejected"), true, detail: ex.Message); }
        finally { if (!ct.IsCancellationRequested) SetBusy(false); }
    }

    private async Task SaveAsync()
    {
        if (busy || candidate == null) return;
        var ct = Lifetime.Token;
        SetBusy(true);
        SetStatus(UiText.Format(T("Uploading"), 0));
        try
        {
            if (ct.IsCancellationRequested) return;
            Added = await client.AddAsync(candidate, ct, new Progress<int>(p =>
            {
                if (!ct.IsCancellationRequested && busy) SetStatus(UiText.Format(T("Uploading"), p));
            }));
#if RD_NATIVE_DESKTOP
            if (!ct.IsCancellationRequested) Accept();
#else
            if (!ct.IsCancellationRequested) DialogResult = Forms.DialogResult.OK;
#endif
        }
        catch (Exception ex) { if (!ct.IsCancellationRequested) SetStatus(T("Failed"), true, detail: ex.Message); }
        finally
        {
            if (!ct.IsCancellationRequested) SetBusy(false);
            else candidate.Dispose();
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing && !busy) candidate?.Dispose();
        base.Dispose(disposing);
    }
}
