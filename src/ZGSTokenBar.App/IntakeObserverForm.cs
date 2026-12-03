using System.Diagnostics;
using System.Text.Json;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class IntakeObserverForm : MonitorPanelForm
{
    private readonly IntakeObserverClient _client;
    private readonly Func<IntakeAccess, CancellationToken, Task<IntakeGatewayOverview>>? _readGlobalOverview;
    private readonly bool _recordReadFailures;
    private readonly bool _zh;
    private readonly FlowLayoutPanel _projects = Flow();
    private readonly ContextMenuStrip _projectMenu = new() { ShowImageMargin = false };
    private IReadOnlyList<IntakeProject> _projectCatalog = [];
    private string? _projectKey;
    private string _projectSignature = "";
    private readonly TextBox _reference = new() { Width = 180, MaxLength = 36, BorderStyle = BorderStyle.None };
    private readonly RouterButton _search = new() { Kind = RouterButtonKind.Primary };
    private readonly RouterButton _refresh = new() { Icon = RouterButtonIcon.Refresh };
    private readonly RouterButton _pin = new() { Icon = RouterButtonIcon.Pin };
    private readonly RouterButton _close = new() { Icon = RouterButtonIcon.Close };
    private readonly RouterButton _open = new(), _copy = new(), _thread = new(), _diagnose = new();
    private readonly CheckBox _blocked = new() { AutoSize = true, Margin = new(8, 4, 5, 0), UseCompatibleTextRendering = true };
    private readonly Label _status = Label(), _detail = Label(), _freshness = Label(), _projectSummary = Label();
    private readonly RouterGrid _recent = Grid(), _timeline = Grid();
    private readonly System.Windows.Forms.Timer _timer = new() { Interval = 10_000 };
    private readonly ToolTip _tips = new();
    private CancellationTokenSource? _request;
    private IntakeAccess? _access;
    private IntakeItem? _item;
    private DateTimeOffset? _observed;
    private bool _fresh, _detailFresh;
    private readonly bool _observeOnShow;
    private readonly TableLayoutPanel _root;
    internal (int Projects, int Recent, int Timeline, bool ItemLoaded, string Status) Observation =>
        (_projectCatalog.Count, _recent.RowCount, _timeline.RowCount, _detailFresh, _status.Text);
    private bool _diagnosticsOpen;
    public override bool InteractionOpen => _diagnosticsOpen || _projectMenu.Visible || _reference.Focused;
    internal IntakeObserverForm(bool chinese, IntakeObserverClient? client = null, bool observeOnShow = true,
        Func<IntakeAccess, CancellationToken, Task<IntakeGatewayOverview>>? readGlobalOverview = null)
    {
        _zh = chinese;
        _recordReadFailures = client is null && observeOnShow;
        _client = client ?? new();
        _readGlobalOverview = readGlobalOverview;
        _observeOnShow = observeOnShow;
        Text = T("工单与分拣", "Work intake");
        SuspendLayout();
        _root = CreatePanelLayout(footerHeight: 28);
        Controls.Add(_root);
        var brand = new MonitorBrandMark(Text, intake: true) { Width = 140, Height = 30, Margin = Padding.Empty };
        _projectSummary.Text = T("只读", "Read only"); _projectSummary.Width = 260;
        _freshness.Width = 140;
        var header = CreateHeader(Flow(brand, _projectSummary), Flow(_freshness, _refresh, _pin, _close), 240);
        _root.Controls.Add(CreateNavigation(header, _projects, T("项目", "Project")), 0, 0);

        _reference.AccessibleName = T("工单号", "Work item number");
        _reference.PlaceholderText = T("输入工单号", "Work item number");
        _refresh.AccessibleName = T("刷新", "Refresh");
        _pin.AccessibleName = T("固定弹层", "Pin");
        _close.AccessibleName = T("收起弹层", "Close");
        _search.Text = T("查工单", "Find");
        _blocked.Text = T("仅阻塞", "Blocked only");
        _blocked.Visible = false;
        _open.Text = T("打开 ZOS", "Open in ZOS");
        _copy.Text = T("复制卡号", "Copy number");
        _thread.Text = T("打开原对话", "Open conversation");
        _diagnose.Text = T("诊断", "Diagnostics");
        foreach (var button in new[] { _refresh, _pin, _close })
            _tips.SetToolTip(button, button.AccessibleName);

        var search = new RouterSurface { Input = true, Width = 180, Height = 26, Padding = new(8, 5, 8, 3) };
        _reference.Dock = DockStyle.Fill; search.Controls.Add(_reference);
        var heading = Label(T("当前工单", "Current item")); heading.Width = 110;
        SetLogicalFont(heading, "Segoe UI", UiTokens.FontBody, FontStyle.Bold);
        var current = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 3 };
        current.ColumnStyles.Add(new(SizeType.Percent, 100));
        foreach (var height in new[] { 28, 28, 32 }) current.RowStyles.Add(new(SizeType.Absolute, height));
        current.Controls.Add(CreateHeader(heading, Flow(search, _search), 268), 0, 0);
        current.Controls.Add(_detail, 0, 1);
        current.Controls.Add(Flow(_open, _copy, _thread, _diagnose), 0, 2);
        var currentSection = RouterSurface.Section(T("当前工单", "Current item"), featured: true); currentSection.Controls.Add(current);
        _root.Controls.Add(currentSection, 0, 1);

        AddColumn(_recent, T("工单", "Item"), 104); AddColumn(_recent, T("标题", "Title"), 0);
        AddColumn(_recent, T("当前状态", "State"), 116); AddColumn(_recent, T("更新", "Updated"), 110);
        AddColumn(_timeline, T("时间", "Time"), 112); AddColumn(_timeline, T("记录", "Event"), 0);
        AddColumn(_timeline, T("结果", "Result"), 122);
        _recent.Columns[0].DefaultCellStyle.ForeColor = UiTokens.Accent;
        _recent.Columns[2].HeaderCell.Style.Alignment = DataGridViewContentAlignment.MiddleCenter;
        _recent.Columns[3].DefaultCellStyle.ForeColor = UiTokens.Muted;
        _recent.Columns[3].HeaderCell.Style.Alignment = _recent.Columns[3].DefaultCellStyle.Alignment = DataGridViewContentAlignment.MiddleRight;
        _timeline.Columns[0].DefaultCellStyle.ForeColor = UiTokens.Muted;
        _timeline.Columns[2].HeaderCell.Style.Alignment = DataGridViewContentAlignment.MiddleCenter;
        _recent.CellPainting += PaintRecentState;
        _timeline.CellPainting += PaintTimelineResult;
        _recent.AccessibleName = T("近期工单", "Recent work items");
        _timeline.AccessibleName = T("工单时间线", "Work item timeline");
        _root.Controls.Add(TableSection(T("工单", "Items"), _recent, Flow(_blocked)), 0, 2);
        _root.Controls.Add(TableSection(T("工单时间线", "Item timeline"), _timeline, Flow()), 0, 3);
        _root.Controls.Add(CreateStatusRow(), 0, 4);

        _detail.Text = T("单击工单查看时间线", "Select a work item to view its timeline");
        SetTimelineEmpty();
        _status.Text = T("连接 ZOS…", "Connecting to ZOS…");
        SetRecentEmpty(T("正在连接 ZOS…", "Connecting to ZOS…"), T("连接后显示工单", "Items appear after connection"));
        _refresh.Click += async (_, _) => await RefreshVisibleAsync();
        _pin.Click += (_, _) => RequestPinChange(!_pinned);
        _close.Click += (_, _) => RequestClose();
        _blocked.CheckedChanged += async (_, _) => await LoadRecentAsync();
        _reference.KeyDown += async (_, e) =>
        {
            if (e.KeyCode != Keys.Enter) return;
            e.SuppressKeyPress = true; await FindAsync();
        };
        _search.Click += async (_, _) => await FindAsync();
        _recent.CellClick += async (_, e) =>
        {
            if (e.RowIndex >= 0 && _fresh && _recent.Rows[e.RowIndex].Tag is IntakeItem row)
            {
                if (!_pinned) RequestPinChange(true);
                await LoadItemAsync(row.Id.ToString("D"));
            }
        };
        _recent.KeyDown += async (_, e) =>
        {
            if (e.KeyCode != Keys.Enter || !_fresh || _recent.CurrentRow?.Tag is not IntakeItem row) return;
            e.SuppressKeyPress = true; await LoadItemAsync(row.Id.ToString("D"));
        };
        _open.Click += (_, _) => OpenItem();
        _copy.Click += (_, _) =>
        {
            try { if (_detailFresh && _item is { Number.Length: > 0 } value) Clipboard.SetText(value.Number); }
            catch (System.Runtime.InteropServices.ExternalException) { _status.Text = T("剪贴板暂不可用", "Clipboard unavailable"); }
        };
        _thread.Click += (_, _) =>
        {
            if (_detailFresh && _item?.Thread is { } id) OpenLink(new Uri("codex://threads/" + id.ToString("D")));
        };
        _diagnose.Click += async (_, _) => await ShowDiagnosticsAsync();
        _timer.Tick += async (_, _) => await RefreshObservationAsync();
        VisibleChanged += (_, _) =>
        {
            if (!Visible) { _timer.Stop(); _request?.Cancel(); return; }
            if (!_observeOnShow) return;
            _timer.Start();
            BeginInvoke(new Action(async () => { if (Visible && !IsDisposed) await RefreshVisibleAsync(); }));
        };
        UpdateButtons();
        ApplyPalette(QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
        ResumeLayout(true);
    }

    private Control TableSection(string title, RouterGrid grid, Control actions)
    {
        Control left;
        if (ReferenceEquals(grid, _recent)) left = Flow(CreateViews());
        else
        {
            var heading = Label(title); heading.Width = 220;
            SetLogicalFont(heading, "Segoe UI", UiTokens.FontBody, FontStyle.Bold);
            left = heading;
        }
        var body = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 2, Margin = Padding.Empty };
        body.ColumnStyles.Add(new(SizeType.Percent, 100));
        body.RowStyles.Add(new(SizeType.Absolute, 30)); body.RowStyles.Add(new(SizeType.Percent, 100));
        var pager = new MonitorTablePager(grid);
        actions.Dock = DockStyle.None; actions.AutoSize = true;
        body.Controls.Add(CreateHeader(left, Flow(new[] { actions }.Concat(pager.Buttons).ToArray()), 300), 0, 0);
        body.Controls.Add(grid, 0, 1);
        var section = RouterSurface.Section(title); section.Controls.Add(body); return section;
    }
    private static FlowLayoutPanel Flow(params Control[] controls)
    {
        var panel = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, WrapContents = false, AutoScroll = false };
        panel.Controls.AddRange(controls); return panel;
    }
    private static Label Label(string text = "") => new() { Text = text, Dock = DockStyle.Fill, AutoEllipsis = true,
        UseCompatibleTextRendering = true, TextAlign = ContentAlignment.MiddleLeft, Margin = Padding.Empty, Height = 26 };
    public override void SetPinned(bool pinned)
    {
        base.SetPinned(pinned);
        _pin.Selected = pinned;
        _pin.AccessibleName = pinned ? T("取消固定", "Unpin") : T("固定弹层", "Pin");
        UpdateButtons();
    }
    private void ApplyProjects()
    {
        if (_projectMenu.Visible) return;
        var signature = _projectKey + "\n" + string.Join("\n", _projectCatalog.Select(project => project.Key + "\0" + project.Title));
        if (_projectSignature == signature) return;
        _projectSignature = signature;
        foreach (Control child in _projects.Controls.Cast<Control>().ToArray()) child.Dispose();
        _projects.Controls.Clear();
        var all = new IntakeProject("", T("全部项目", "All projects"));
        var catalog = new[] { all }.Concat(_projectCatalog).ToArray();
        var shown = catalog.Take(3).ToList();
        if (_projectCatalog.FirstOrDefault(project => project.Key == _projectKey) is { } selected && !shown.Contains(selected))
        { shown.RemoveAt(shown.Count - 1); shown.Add(selected); }
        foreach (var project in shown)
        {
            var button = new RouterButton { Text = project.Title, Selected = project.Key.Length == 0 ? _projectKey is null : project.Key == _projectKey,
                AccessibleName = T("切换项目 ", "Select project ") + project.Title, Font = (Font)Font.Clone(),
                AutoSize = false, Height = (int)(26 * _popoverScale), Width = Math.Min((int)(200 * _popoverScale),
                    TextRenderer.MeasureText(project.Title, Font).Width + (int)(20 * _popoverScale)),
                Palette = new(UiTokens.CardSurface) };
            button.Click += async (_, _) =>
            {
                if (!_pinned) RequestPinChange(true);
                var selectedKey = project.Key.Length == 0 ? null : project.Key;
                if (_projectKey == selectedKey) return;
                _projectKey = selectedKey;
                ApplyProjects();
                ClearItem();
                await LoadRecentAsync();
            };
            _projects.Controls.Add(button);
        }
        foreach (var item in _projectMenu.Items.Cast<ToolStripItem>().ToArray()) item.Dispose();
        _projectMenu.Items.Clear();
        foreach (var project in catalog.Except(shown))
        {
            var item = new ToolStripMenuItem(project.Title);
            item.Click += async (_, _) =>
            {
                if (!_pinned) RequestPinChange(true);
                var selectedKey = project.Key.Length == 0 ? null : project.Key;
                if (_projectKey == selectedKey) return;
                _projectKey = selectedKey;
                ApplyProjects();
                ClearItem();
                await LoadRecentAsync();
            };
            _projectMenu.Items.Add(item);
        }
        if (_projectMenu.Items.Count > 0)
        {
            var moreText = T("更多", "More");
            var more = new RouterButton
            {
                Text = moreText,
                AccessibleName = T("更多项目", "More projects"),
                Font = (Font)Font.Clone(),
                AutoSize = false,
                Height = (int)(26 * _popoverScale),
                Width = Math.Min((int)(96 * _popoverScale), TextRenderer.MeasureText(moreText, Font).Width + (int)(20 * _popoverScale)),
                Palette = new(UiTokens.CardSurface),
            };
            more.Click += (_, _) => _projectMenu.Show(more, new Point(0, more.Height));
            _projects.Controls.Add(more);
        }
        ResetProjectSummary();
    }

    private void ResetProjectSummary() =>
        _projectSummary.Text = T($"只读 · {_projectCatalog.Count} 个项目", $"Read only · {_projectCatalog.Count} projects");

    protected override void ApplyPalette(QuotaBackgroundTheme theme)
    {
        var palette = new RouterVisualPalette(UiTokens.CardSurface);
        ApplyMonitorPalette(palette, _detail);
        _detail.ForeColor = _item is null ? palette.Muted : UiTokens.TextStrong;
        _projectMenu.Renderer = new DarkContextMenuRenderer(palette.Surface, palette.Input, palette.Border, palette.Text, palette.Muted);
        _projectMenu.Font = Font;
    }

    private void PaintRecentState(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex < 0 || e.ColumnIndex != 2 || _recent.Rows[e.RowIndex].Tag is not IntakeItem item) return;
        _recent.PaintPill(e, ShowingTriageRecords ? UiTokens.Info : StateAccent(item.Blocked, item.Phase, item.Status));
    }

    private void PaintTimelineResult(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex < 0 || e.ColumnIndex != 2 || _timeline.Rows[e.RowIndex].Tag is not string status || status.Length == 0) return;
        _timeline.PaintPill(e, StateAccent(status == "blocked", "", status));
    }

    private static Color StateAccent(bool blocked, string phase, string status) => blocked
        ? UiTokens.Warning
        : phase == "running" || status == "passed"
            ? UiTokens.Positive
            : status is "rework" or "pending_acceptance"
                ? UiTokens.Warning
                : phase is "queued" or "starting" || status is "pending_triage" or "pending_execution"
                    ? UiTokens.Info
                    : UiTokens.Muted;
    internal Task RefreshObservationAsync()
    {
        if (!Visible || _request is not null) return Task.CompletedTask;
        if (ShowingTriageRecords)
            return _access is { } access ? RecheckHistoryAccessAsync(access) : Task.CompletedTask;
        return InteractionOpen ? Task.CompletedTask : RefreshVisibleAsync();
    }

    private Task RecheckHistoryAccessAsync(IntakeAccess previous) => ReadAsync(async token =>
    {
        if (previous.ExpiresAt <= DateTimeOffset.UtcNow) throw new IntakeReadException("signed_out");
        var access = await RefreshAccessAsync(token);
        if (access.Projects.Count == 0)
        {
            NoReadableProjects();
            return;
        }
        if (!previous.SameSession(access))
        {
            _status.Text = T("账号权限已变化，请刷新工单列表", "Account access changed. Refresh the item list");
            SetRecentEmpty(T("工单暂不可用", "Work items unavailable"), _status.Text);
        }
    }, accessOnly: true);

    internal Task RefreshVisibleAsync() => ReadAsync(async token =>
    {
        var access = await RefreshAccessAsync(token);
        if (access.Projects.Count == 0) { NoReadableProjects(); return; }
        // RefreshAccess may clear the selection after an identity or permission change.
        var selected = _item;
        var rows = await ReadVisibleRowsAsync(access, token);
        token.ThrowIfCancellationRequested();
        ApplyRecentRows(rows);
        var historyCapped = selected is not null && await ReadItemDataAsync(selected.Id.ToString("D"), access, token);
        Observe(selected is null ? RecentMessage(rows.Count)
            : historyCapped
                ? T("列表与当前工单已更新 · 显示最近 60 条历史", "Recent items and selected item updated · Up to 60 recent history entries")
                : T("列表与当前工单已更新；状态来自 ZOS", "Recent items and selected item updated from ZOS"));
    }, preserveRecent: true, refreshingRecent: true);

    private async Task FindAsync()
    {
        var text = _reference.Text.Trim();
        if (!IntakeObserverClient.IsReference(text))
        {
            _status.Text = T("请输入有效的工单号", "Enter a valid work item number");
            return;
        }
        await LoadItemAsync(text);
    }

    internal Task LoadRecentAsync(int triageOffset = 0) => ReadAsync(async token =>
    {
        _triageOffset = triageOffset;
        _triageNextOffset = null;
        _recent.Rows.Clear();
        ClearItem();
        var access = await RefreshAccessAsync(token);
        if (access.Projects.Count == 0) { NoReadableProjects(); return; }
        var rows = await ReadVisibleRowsAsync(access, token);
        token.ThrowIfCancellationRequested();
        ApplyRecentRows(rows);
        Observe(RecentMessage(rows.Count));
    });

    private void NoReadableProjects()
    {
        ClearSensitive();
        _status.Text = T("当前账号没有可读工单项目", "This account has no readable work item projects");
        SetRecentEmpty(T("没有可读工单项目", "No readable work item projects"),
            T("请检查 ZOS 账号的项目读取权限后刷新", "Check your ZOS account's project read access, then refresh"));
    }

    private string RecentMessage(int count)
    {
        if (ShowingTriageRecords)
            return T($"本批 {count} 条分拣记录 · 按工单更新时间排列", $"{count} triage records in this batch · Ordered by item update");
        return count == 0
            ? T("当前视图没有匹配工单", "No matching work items in this view")
            : T($"显示最近 {count} 条 · 单击查看时间线", $"Latest {count} items · Select for timeline");
    }

    private void ApplyRecentRows(IReadOnlyList<IntakeItem> items)
    {
        SetGridRows(_recent, items.Select(row => (new object?[] { row.Number, row.Title,
            ShowingTriageRecords && row.Triage is { } record ? TriageResult(record) : ItemState(row),
            At(row.UpdatedAt) }, (object?)row)).ToArray());
        if (ShowingTriageRecords)
            for (var index = 0; index < items.Count; index++)
                _recent.Rows[index].Cells[2].ToolTipText = items[index].Triage?.Summary ?? "";
        _fresh = true;
        SetRecentEmpty(ViewEmptyTitle(), ShowingTriageRecords && _triageNextOffset.HasValue
            ? T("点“更早”继续查看", "Choose Older to continue")
            : T("切换视图或项目查看其他工单", "Switch view or project to see other items"));
    }

    internal Task LoadItemAsync(string reference) => ReadAsync(async token =>
    {
        var referenceChanged = _item is not { } old || (!string.Equals(old.Id.ToString("D"), reference, StringComparison.OrdinalIgnoreCase)
            && !string.Equals(old.Number, reference, StringComparison.OrdinalIgnoreCase));
        if (referenceChanged) ClearItem();
        SetTimelineEmpty(T("正在读取时间线…", "Reading timeline…"), T("正在等待工单历史", "Waiting for item history"));
        var access = await RefreshAccessAsync(token);
        var historyCapped = await ReadItemDataAsync(reference, access, token);
        Observe(historyCapped ? T("显示最近 60 条工单历史", "Showing up to 60 recent history entries")
            : T("工单时间线已更新", "Item timeline updated"));
    }, preserveRecent: true);

    private async Task<bool> ReadItemDataAsync(string reference, IntakeAccess access, CancellationToken token)
    {
        var item = await _client.ItemAsync(reference, token);
        if (!access.Projects.Any(project => project.Key == item.Project)) throw new IntakeReadException("denied");
        var history = await _client.HistoryAsync(item.Id, token);
        token.ThrowIfCancellationRequested();
        var rows = new List<(object?[] Values, object? Tag)>
        {
            (new object?[] { At(item.UpdatedAt), T("原卡当前", "Current item"), ItemState(item) }, (object?)(item.Blocked ? "blocked" : item.Status)),
        };
        if (item.EvidenceMode.Length > 0)
            rows.Add((new object?[] { "—", T("原对话补交已记录", "Original conversation delivery recorded"), "" }, null));
        foreach (var row in history)
            rows.Add((new object?[] { At(row.Timestamp), Command(row.Command, row.Status), State(row.Status) }, (object?)row.Status));
        _item = item;
        _detail.Text = $"{item.Number} · {item.Project} · {item.Title}";
        _detail.ForeColor = UiTokens.TextStrong;
        var detailTip = item.Triage is { Summary.Length: > 0 } record
            ? $"{_detail.Text}{Environment.NewLine}{TriageResult(record)} · {record.Summary}"
            : _detail.Text;
        _tips.SetToolTip(_detail, detailTip);
        _detail.AccessibleDescription = detailTip;
        SetGridRows(_timeline, rows);
        _detailFresh = true;
        return history.Count == IntakeObserverClient.HistoryLimit;
    }

    private static void SetGridRows(DataGridView grid, IReadOnlyList<(object?[] Values, object? Tag)> rows)
    {
        var selected = grid.SelectedRows.Cast<DataGridViewRow>().Select(row => row.Tag).OfType<IntakeItem>().FirstOrDefault()?.Id;
        var selectedColumn = grid.CurrentCell?.ColumnIndex ?? 0;
        grid.SuspendLayout();
        try
        {
            grid.CurrentCell = null;
            // Preserve row objects and page offsets on ordinary refreshes.
            for (var index = 0; index < rows.Count; index++)
            {
                if (index >= grid.RowCount) grid.Rows.Add();
                var row = grid.Rows[index];
                for (var column = 0; column < rows[index].Values.Length; column++)
                    if (!Equals(row.Cells[column].Value, rows[index].Values[column]))
                        row.Cells[column].Value = rows[index].Values[column];
                row.Tag = rows[index].Tag;
            }
            while (grid.RowCount > rows.Count) grid.Rows.RemoveAt(grid.RowCount - 1);
            grid.CurrentCell = null;
            grid.ClearSelection();
            if (selected is { } id)
            {
                var row = grid.Rows.Cast<DataGridViewRow>().FirstOrDefault(row => row.Tag is IntakeItem entry && entry.Id == id);
                if (row is { Visible: true })
                {
                    grid.CurrentCell = row.Cells[selectedColumn];
                    row.Selected = true;
                }
            }
        }
        finally { grid.ResumeLayout(true); }
    }
    private async Task ShowDiagnosticsAsync()
    {
        if (_item is not { } selected) return;
        var bundle = await LoadDiagnosticsAsync();
        if (bundle is null || IsDisposed || !Visible || !_pinned || !_detailFresh || _item?.Id != selected.Id) return;
        var record = JsonSerializer.Serialize(new { workItemId = selected.Id, diagnostics = bundle });
        _diagnosticsOpen = true;
        try
        {
            using var dialog = new MonitorRecordDialog(T("工单诊断", "Work item diagnostics"), selected.Number + " · " + selected.Title,
                DiagnosticSummary(bundle), record, _zh);
            dialog.ShowDialog(this);
        }
        finally { _diagnosticsOpen = false; }
    }

    internal async Task<IntakeDiagnostics?> LoadDiagnosticsAsync()
    {
        if (!_detailFresh || _item is not { } selected) return null;
        IntakeDiagnostics? result = null;
        await ReadAsync(async token =>
        {
            var access = await RefreshAccessAsync(token);
            if (_item?.Id != selected.Id || !access.Projects.Any(project => project.Key == selected.Project))
                throw new IntakeReadException("account_changed");
            var bundle = await _client.DiagnosticsAsync(selected.Id, token);
            token.ThrowIfCancellationRequested();
            result = bundle;
            _status.Text = DiagnosticStatus(bundle);
        }, diagnosticOnly: true);
        return result;
    }

    private string DiagnosticStatus(IntakeDiagnostics bundle) => bundle.Status == "partial" || bundle.HasMore
        ? T("仅有部分记录，派发尚未确认", "Partial records. Dispatch is unconfirmed.")
        : bundle.Events.Count == 0 ? T("暂无诊断事件，派发尚未确认", "No diagnostic events. Dispatch is unconfirmed.")
        : T($"已读取 {bundle.Events.Count} 条诊断事件", $"Read {bundle.Events.Count} diagnostic events");

    private string DiagnosticSummary(IntakeDiagnostics bundle) => DiagnosticStatus(bundle) + Environment.NewLine
        + T($"核实记录  {bundle.FactCount} 条", $"Verified facts  {bundle.FactCount}");

    private async Task<IntakeAccess> RefreshAccessAsync(CancellationToken token)
    {
        var access = await _client.AccessAsync(token);
        token.ThrowIfCancellationRequested();
        if (access.ExpiresAt <= DateTimeOffset.UtcNow) throw new IntakeReadException("signed_out");
        if (_access is not null && !_access.SameSession(access)) ClearSensitive();
        _access = access;
        _projectCatalog = access.Projects;
        if (_projectKey is not null && !_projectCatalog.Any(project => project.Key == _projectKey)) _projectKey = null;
        ApplyProjects();
        return access;
    }

    private async Task ReadAsync(Func<CancellationToken, Task> work, bool diagnosticOnly = false, bool preserveRecent = false,
        bool refreshingRecent = false, bool accessOnly = false)
    {
        _request?.Cancel();
        using var operation = new CancellationTokenSource();
        _request = operation;
        if (!accessOnly)
        {
            _status.Text = T("读取中…", "Reading…");
            if (!diagnosticOnly)
            {
                _detailFresh = false;
                if (!preserveRecent)
                {
                    _fresh = false;
                    SetRecentEmpty(T("正在读取工单…", "Reading work items…"), T("首次连接可能需要几秒", "The first connection can take a few seconds"));
                }
            }
            UpdateButtons();
        }
        try { await work(operation.Token); }
        catch (OperationCanceledException) when (operation.IsCancellationRequested) { }
        catch (IntakeReadException error)
        {
            if (operation.IsCancellationRequested || IsDisposed) return;
            if (_recordReadFailures)
                AppDiagnostics.RecordMonitorFailure("intake", diagnosticOnly ? "diagnostics" : "work-items", _projectKey ?? "all", error.Code);
            if (error.Code is "signed_out" or "not_installed" or "install_invalid" or "account_changed"
                || error.Code == "denied" && !diagnosticOnly || _access?.ExpiresAt <= DateTimeOffset.UtcNow)
                ClearSensitive();
            if (!diagnosticOnly && _itemsView == IntakeItemsView.Overview) ResetProjectSummary();
            _status.Text = error.Code switch
            {
                "denied" when diagnosticOnly => T("当前账号无诊断权限；工单记录仍可查看", "Diagnostics are restricted; item history is still available"),
                "denied" => T("当前 ZOS 账号没有此项读取权限", "The current ZOS account does not have access"),
                "signed_out" => T("请先在 ZOS CLI 登录后刷新", "Sign in to the ZOS CLI, then refresh"),
                "account_changed" => T("账号权限已变化，请刷新工单列表", "Account access changed. Refresh the item list"),
                "not_found" => T("找不到工单或当前不可见", "Work item is missing or not visible"),
                "no_work_items" => T("此项目尚未提供工单", "Work items aren't available for this project"),
                "invalid" => T("返回数据不完整，请刷新", "Incomplete response; try refreshing"),
                "not_installed" => T("请先安装 Zero OS CLI", "Install the Zero OS CLI first"),
                "install_invalid" => T("Zero OS CLI 安装不可读", "The Zero OS CLI installation could not be verified"),
                _ => T("暂不可用，稍后刷新", "Unavailable. Try refreshing later"),
            };
            if (!diagnosticOnly && _observed is { } seen)
                _freshness.Text = T("上次更新 ", "Last updated ") + seen.ToString("HH:mm:ss");
            if (!diagnosticOnly && (!preserveRecent || refreshingRecent)) SetRecentEmpty(T("工单暂不可用", "Work items unavailable"), _status.Text);
            else if (!diagnosticOnly) SetTimelineEmpty(T("时间线暂不可用", "Timeline unavailable"), _status.Text);
        }
        finally
        {
            if (ReferenceEquals(_request, operation))
            {
                _request = null;
                if (!IsDisposed) UpdateButtons();
            }
        }
    }

    private void Observe(string message)
    {
        _observed = DateTimeOffset.Now;
        _freshness.Text = T("更新于 ", "Updated ") + _observed.Value.ToString("HH:mm:ss");
        _status.Text = message;
    }

    private void ClearSensitive()
    {
        _fresh = false;
        _recent.Rows.Clear();
        _projectMenu.Close();
        _projectCatalog = []; _projectKey = null; ApplyProjects();
        _access = null;
        _triageOffset = 0;
        _triageNextOffset = null;
        _observed = null;
        _freshness.Text = "";
        ClearItem();
    }

    private void ClearItem()
    {
        _item = null;
        _detailFresh = false;
        _timeline.Rows.Clear();
        _detail.Text = T("单击工单查看时间线", "Select a work item to view its timeline");
        _detail.ForeColor = UiTokens.Muted;
        _tips.SetToolTip(_detail, "");
        _detail.AccessibleDescription = "";
        SetTimelineEmpty();
        UpdateButtons();
    }

    private void UpdateButtons()
    {
        _reference.Enabled = _search.Enabled = _blocked.Enabled = _pinned && _request is null;
        _triageNewer.Enabled = _pinned && _request is null && _triageOffset > 0;
        _triageOlder.Enabled = _pinned && _request is null && _triageNextOffset.HasValue;
        _copy.Enabled = _pinned && _request is null && _detailFresh && _item is { Number.Length: > 0 };
        _open.Enabled = _pinned && _request is null && _detailFresh && _item is { } value && _client.WorkItemLink(value.Id) is not null;
        _thread.Enabled = _pinned && _request is null && _detailFresh && _item?.Thread is not null;
        _diagnose.Enabled = _pinned && _request is null && _detailFresh && _item is not null;
    }

    private void OpenItem()
    {
        if (!_detailFresh || _item is not { } item || _client.WorkItemLink(item.Id) is not { } link) return;
        OpenLink(link);
    }

    private void OpenLink(Uri link)
    {
        try { Process.Start(new ProcessStartInfo(link.AbsoluteUri) { UseShellExecute = true }); }
        catch (System.ComponentModel.Win32Exception) { _status.Text = T("无法打开链接", "Could not open link"); }
    }

    private string ItemState(IntakeItem row) => row.Blocked ? T("阻塞", "Blocked") : row.Phase switch
    {
        "queued" => row.Status == "rework" ? T("返工排队", "Rework queued") : T("已排队", "Queued"),
        "starting" => T("准备启动", "Starting"),
        "running" => row.Status == "rework" ? T("返工中", "Rework running") : T("执行中", "Running"),
        _ => State(row.Status),
    };

    private string State(string value) => value switch
    {
        "pending_triage" => T("待分拣", "Needs triage"),
        "pending_execution" => T("待执行", "Needs execution"),
        "pending_acceptance" => T("待验收", "Needs review"),
        "rework" => T("返工", "Rework"),
        "passed" => T("已结案", "Closed"),
        "screened_no_issue" => T("历史归档", "Historically archived"),
        _ => "—",
    };

    private string Command(string value, string status) => value switch
    {
        "create" => T("录入工单", "Item created"),
        "triage" => T("分拣决定", "Triage decision"),
        "record_precheck_no_issue" when status == "screened_no_issue" => T("预检归档", "Precheck archived"),
        "record_precheck_no_issue" or "record_precheck_review" => T("预检待复核", "Precheck review requested"),
        "request_execution" => T("请求执行", "Execution requested"),
        "rework" => T("人工退回返工", "Rework requested"),
        "mark_blocked" => T("报告阻塞", "Blocker recorded"),
        "resolve_blocker" => T("解除阻塞", "Blocker resolved"),
        "submit_result" => T("提交待验收", "Submitted for review"),
        "accept" => T("人工验收", "Human acceptance"),
        "direct_close" or "close_investigation" => T("人工结案", "Closed by reviewer"),
        _ => value,
    };

    private string T(string zh, string en) => _zh ? zh : en;
    private static string At(DateTimeOffset? value) => value?.ToLocalTime().ToString("MM-dd HH:mm") ?? "—";

    internal static RouterGrid Grid()
    {
        var palette = new RouterVisualPalette(UiTokens.CardSurface);
        var view = new RouterGrid
        {
            Dock = DockStyle.Fill, BackgroundColor = palette.Surface, GridColor = palette.Border,
            BorderStyle = BorderStyle.None, CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal,
            ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None,
            ReadOnly = true, MultiSelect = false, RowHeadersVisible = false,
            AllowUserToAddRows = false, AllowUserToDeleteRows = false, AllowUserToResizeRows = false,
            SelectionMode = DataGridViewSelectionMode.FullRowSelect, EnableHeadersVisualStyles = false,
            AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.None,
            ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing,
            ScrollBars = ScrollBars.None,
        };
        view.ColumnHeadersDefaultCellStyle.BackColor = view.ColumnHeadersDefaultCellStyle.SelectionBackColor = palette.Surface;
        view.ColumnHeadersDefaultCellStyle.ForeColor = view.ColumnHeadersDefaultCellStyle.SelectionForeColor = palette.Muted;
        view.ColumnHeadersDefaultCellStyle.Padding = view.DefaultCellStyle.Padding = new Padding(4);
        view.DefaultCellStyle.BackColor = palette.Surface;
        view.DefaultCellStyle.ForeColor = UiTokens.Text;
        view.DefaultCellStyle.SelectionBackColor = UiTokens.Mix(palette.Surface, palette.Accent, .20f);
        view.DefaultCellStyle.SelectionForeColor = UiTokens.TextStrong;
        return view;
    }

    internal static void AddColumn(DataGridView grid, string title, int width) => grid.Columns.Add(new DataGridViewTextBoxColumn
    {
        HeaderText = title, ReadOnly = true, SortMode = DataGridViewColumnSortMode.NotSortable,
        MinimumWidth = 40, FillWeight = width == 0 ? 340 : width,
        AutoSizeMode = DataGridViewAutoSizeColumnMode.Fill,
    });

    protected override void Dispose(bool disposing)
    {
        if (disposing) { _request?.Cancel(); _timer.Dispose(); _tips.Dispose(); _projectMenu.Dispose(); }
        base.Dispose(disposing);
    }
}
