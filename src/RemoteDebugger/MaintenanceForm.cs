using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

#if RD_NATIVE_DESKTOP
internal sealed class MaintenanceForm : NativeMaintenanceDialog
#else
internal sealed class MaintenanceForm : MaintenanceDialog
#endif
{
    private sealed record Choice(string Name, string Id, string Version, string Hash)
    {
        public override string ToString() => Name;
    }

    private readonly MaintenanceClient client;
    private readonly string fingerprint, computer;
#if !RD_NATIVE_DESKTOP
    private readonly WorkspaceLabel heading, identity, fieldLabel, version, versionLabel;
    private readonly Forms.Control person;
    private readonly ConnectionComboBox choices = new() { Name = "maintenanceChoice", DropDownStyle = Forms.ComboBoxStyle.DropDownList };
    private bool CanSubmit { get => Primary.Enabled; set => Primary.Enabled = value; }
#endif
#if !RD_NATIVE_DESKTOP
    private readonly Forms.Timer timer = new() { Interval = 5000 };
#endif
    private readonly List<Choice> packages = [];
    private MaintenanceDevice? device;
    private MaintenanceJob[] jobs = [];
    private Manifest? release;
    private int softwareIndex;
    private bool debugger, busy, refreshing, loaded, offline, targetChanged, accountChanged, rollback;

#if RD_NATIVE_DESKTOP
    internal MaintenanceForm(nint owner, string root, string computer, string fingerprint)
#else
    internal MaintenanceForm(Forms.Form owner, string root, string computer, string fingerprint)
#endif
        : base(owner, T("Title"), computer, "\uE90F", T("Software"), "Remote Debugger")
    {
        client = new(root);
        this.fingerprint = fingerprint;
        this.computer = computer;
#if RD_NATIVE_DESKTOP
        Bind(Switch, Choose, SubmitAsync);
#else
        Name = "maintenanceDialog";
        heading = Caption("accountLabel", "", 0, 10, 602, 34, parent: Body);
        person = Place(UiGlyph.Icon(UiGlyph.Person, 39, Ink), 0, 48, 41, 46, Body);
        identity = Caption("account", "", 60, 53, 540, 36, parent: Body);
        fieldLabel = Caption("choiceLabel", "", 0, 119, 600, 33, parent: Body);
        choices.Font = Face(21);
        choices.ForeColor = Ink;
        var field = ConnectionField.Wrap(choices, fill: Color.FromArgb(253, 253, 254));
        field.Dock = Forms.DockStyle.None;
        Place(field, 0, 159, 602, 49, Body);
        versionLabel = Caption("versionLabel", "", 0, 234, 300, 34, parent: Body);
        version = Caption("availableVersion", "", 300, 234, 302, 34, parent: Body);
        version.TextAlign = ContentAlignment.MiddleRight;
        FirstTab.Click += (_, _) => Switch(false);
        SecondTab.Click += (_, _) => Switch(true);
        choices.SelectionChangeCommitted += (_, _) => BeginInvoke(() => Choose(choices.SelectedIndex));
        Primary.Click += async (_, _) => await SubmitAsync();
        timer.Tick += async (_, _) => await RefreshAsync();
        Disposed += (_, _) => timer.Dispose();
#endif
        Shown += async (_, _) => await LoadAsync();
        Switch(false);
    }

    private async Task LoadAsync()
    {
        // Each source is independent. A missing software feed cannot prevent repair.
        async Task<T?> Read<T>(Task<T> task) where T : class
        {
            try { return await task; }
            catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return null; }
        }
        var ct = Lifetime.Token;
        var status = RefreshAsync();
        var software = Read(client.SoftwareAsync(ct));
        var catalog = Read(client.CatalogAsync(ct));
        var signed = Read(client.DebuggerAsync(ct));
        await Task.WhenAll(status, software, catalog, signed);
        if (ct.IsCancellationRequested) return;
        release = await signed;
        if (await software is { } game)
            packages.Add(new("Solitaire Collection", game.Product, game.Version, game.Sha256));
        foreach (var app in await catalog ?? []) packages.Add(FromCatalog(app));
        loaded = true;
        Switch(debugger);
#if RD_NATIVE_DESKTOP
        long due = Environment.TickCount64 + 5000;
        OnTick = async () =>
        {
            if (Environment.TickCount64 < due) return;
            due = Environment.TickCount64 + 5000;
            await RefreshAsync();
        };
#else
        timer.Start();
#endif
    }

    private static Choice FromCatalog(CatalogEntry app) => new($"{app.Name}  ·  {app.Version}", app.Id, app.Version, app.Sha256);

    private async Task RefreshAsync()
    {
        if (refreshing || busy) return;
        refreshing = true;
        var ct = Lifetime.Token;
        try
        {
            var status = await client.StatusAsync(ct);
            if (ct.IsCancellationRequested || busy) return;
            offline = false;
            var current = status.Devices.SingleOrDefault(x => x.Fingerprint == fingerprint);
            // Never silently switch the account underneath an open Install button.
            targetChanged = device != null && device.Target != current?.Target;
            accountChanged = device is { Account.Length: > 0 } && current?.Account != device.Account;
            if (!targetChanged)
                device = accountChanged ? current! with { Account = device!.Account, AccountName = device.AccountName } : current;
            jobs = status.Jobs;
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); offline = true; }
        finally
        {
            refreshing = false;
            if (!ct.IsCancellationRequested && !busy) Render();
        }
    }

    private void Switch(bool rd)
    {
        debugger = rd;
#if !RD_NATIVE_DESKTOP
        SelectTab(rd);
        heading.Text = T(rd ? "InstalledVersion" : "Account");
        person.Visible = !rd;
        identity.Left = Px(rd ? 5 : 60);
        fieldLabel.Text = choices.AccessibleName = UiText.Get(rd ? "Action" : "Application");
        choices.BeginUpdate();
        choices.Items.Clear();
#endif
        List<string> labels = [];
        if (rd) labels.AddRange([T("RepairOption"), T("RollbackOption")]);
        else
        {
            labels.AddRange(packages.Select(x => x.Name));
            if (packages.Count == 0) labels.Add(loaded ? T("Choose") : UiText.Get("Loading"));
            labels.AddRange([T("SearchMore"), T("BrowseMore")]);
            if (packages.ElementAtOrDefault(softwareIndex) is { Id: not MaintenanceOrder.Solitaire }) labels.Add(T("Remove") + "…");
        }
        int index = rd ? rollback ? 1 : 0 : softwareIndex;
#if RD_NATIVE_DESKTOP
        SetChoices(rd, T(rd ? "InstalledVersion" : "Account"), UiText.Get(rd ? "Action" : "Application"), labels, index);
#else
        choices.Items.AddRange(labels.ToArray());
        choices.SelectedIndex = index;
        choices.EndUpdate();
#endif
        Render();
    }

    private async void Choose(int index)
    {
        if (busy || IsDisposed || index < 0) return;
        if (debugger) rollback = index == 1;
        else if (index < Math.Max(packages.Count, 1)) softwareIndex = index;
        else
        {
            int command = index - Math.Max(packages.Count, 1);
#if !RD_NATIVE_DESKTOP
            choices.SelectedIndex = softwareIndex;
#endif
            if (command == 2 && packages.ElementAtOrDefault(softwareIndex) is { Id: not MaintenanceOrder.Solitaire })
            {
                var old = packages[softwareIndex];
                if (!Confirm(UiText.Format(T("RemoveConfirm"), old.Name))) return;
                SetBusy(true);
                if (Lifetime.IsCancellationRequested) return;
                try { await client.RemoveAsync(old.Id, Lifetime.Token); packages.RemoveAt(softwareIndex); softwareIndex = 0; }
                catch (Exception ex) { if (!IsDisposed) Fail(ex); return; }
                finally { if (!IsDisposed) SetBusy(false); }
            }
            else
            {
#if RD_NATIVE_DESKTOP
                using var dialog = new AddApplicationForm(Handle, client, command == 1);
                if (!dialog.ShowModal() || dialog.Added is not { } entry) return;
#else
                using var dialog = new AddApplicationForm(this, client, command == 1);
                if (dialog.ShowModal(this) != Forms.DialogResult.OK || dialog.Added is not { } entry) return;
#endif
                packages.RemoveAll(p => p.Id == entry.Id);
                packages.Add(FromCatalog(entry));
                softwareIndex = packages.Count - 1;
            }
        }
        if (!IsDisposed) Switch(debugger);
    }

    private Choice? Selected => !debugger ? packages.ElementAtOrDefault(softwareIndex) :
        rollback ? device is { Version: { } v, Sha256: { } hash } ? new("", MaintenanceOrder.Debugger, v, hash) : null :
        release is { } rd ? new("", MaintenanceOrder.Debugger, rd.Version, rd.Sha256) : null;

    private void Render()
    {
        var item = Selected;
        bool solitaire = item?.Id == MaintenanceOrder.Solitaire;
        string operation = debugger ? rollback ? "Rollback" : "Repair" : "Install";
        string account = debugger ? device?.Version ?? "—" : device?.AccountName is { Length: > 0 } user ? user : "—";
        string label = T(debugger && rollback ? "Restore" : "Version");
        string available = debugger && rollback ? T("Previous") : item?.Version ?? "—";
        string hint = T(debugger ? operation + "Hint" : solitaire ? "SolitaireHint" : "InstallHint");
        string action = T(solitaire ? "InstallUpdate" : operation);
#if RD_NATIVE_DESKTOP
        SetFields(account, label, available, hint, action, loaded && !busy);
#else
        identity.Text = account;
        versionLabel.Text = label;
        version.Text = available;
        Hint.Text = hint;
        Primary.Text = action;
        choices.Enabled = loaded && !busy;
#endif
        CanSubmit = false;
        if (busy || !loaded) { SetStatus(UiText.Get("Loading")); return; }
        if (offline) { SetStatus(T("Unavailable"), true); return; }
        if (device == null) { SetStatus(T("Unenrolled"), true); return; }
        if (targetChanged || !debugger && accountChanged) { SetStatus(T("Changed"), true); return; }
        if (!debugger && !MaintenanceOrder.Hash(device.Account)) { SetStatus(T("NoAccount")); return; }
        if (item == null) { SetStatus(T("NoRelease"), true); return; }
        var job = JobFor(jobs, device, operation.ToLowerInvariant(), item.Id, item.Hash, out bool blocked);
        if (blocked) { SetStatus(T("OtherJob")); return; }
        CanSubmit = job?.State is not ("queued" or "waiting" or "downloading" or "installing" or "pendingActivation") &&
            (debugger || job?.State != "installed");
        if (job == null) SetStatus(T(operation + "Ready"));
        else
        {
            string key = job.State switch
            {
                "queued" => "Queued", "waiting" when job.Detail == "InUse" => "InUse",
                "waiting" => "Waiting", "downloading" => "Downloading",
                "installing" => "Installing", "pendingActivation" => "NextLaunch", "installed" => "Installed",
                "rolledBack" => "RolledBack", "superseded" => "Superseded", "cancelled" => "Cancelled",
                "revoked" => "Revoked", "expired" => "Expired", _ => "Failed"
            };
            SetStatus(T(key), key is "Failed" or "Revoked" or "Expired", key is "Installed" or "RolledBack",
                $"{T(key)} · {job.Order.Version} · {job.Detail}");
        }
    }

    internal static MaintenanceJob? JobFor(MaintenanceJob[] jobs, MaintenanceDevice device, string action, string id, string hash, out bool blocked)
    {
        bool install = action == "install";
        var channel = jobs.Where(j => j.Order.Target == device.Target && j.Order.IsSoftware == install)
            .OrderByDescending(j => j.UpdatedUtc);
        bool Matches(MaintenanceJob j) => j.Order.Operation == action && j.Order.PackageId == id &&
            (!install || j.Order.Account == device.Account && j.Order.Sha256 == hash);
        var active = channel.FirstOrDefault(j => j.State is "queued" or "waiting" or "downloading" or "installing");
        blocked = active != null && !Matches(active);
        return blocked ? null : active ?? channel.FirstOrDefault(Matches);
    }

#if !RD_NATIVE_DESKTOP
    private bool Confirm(string message) => Forms.MessageBox.Show(this, message, T("Title"), Forms.MessageBoxButtons.YesNo,
        Forms.MessageBoxIcon.Warning, Forms.MessageBoxDefaultButton.Button2) == Forms.DialogResult.Yes;
#endif

    private void SetBusy(bool value)
    {
        busy = value;
#if RD_NATIVE_DESKTOP
        SetBusyState(value);
#else
        FirstTab.Enabled = SecondTab.Enabled = choices.Enabled = !value;
#endif
        if (value) { CanSubmit = false; SetStatus(UiText.Get("Loading")); }
    }

    private void Fail(Exception ex) => SetStatus(T("Failed"), true, detail: ex.Message);

    private async Task SubmitAsync()
    {
        if (busy || device is not { } target || Selected is not { } package || !CanSubmit) return;
        string action = debugger ? rollback ? "rollback" : "repair" : "install";
        if (action == "rollback" && !Confirm(UiText.Format(T("RollbackConfirm"), computer))) return;
        SetBusy(true);
        if (Lifetime.IsCancellationRequested) return;
        var ct = Lifetime.Token;
        try
        {
            await client.SubmitAsync(target, action, package.Version, package.Hash, debugger ? "-" : target.Account, ct, package.Id);
            if (!ct.IsCancellationRequested) SetStatus(T("Queued"));
        }
        catch (Exception ex) { if (!ct.IsCancellationRequested) Fail(ex); return; }
        finally { if (!ct.IsCancellationRequested) SetBusy(false); }
        if (!ct.IsCancellationRequested) await RefreshAsync();
    }
}
