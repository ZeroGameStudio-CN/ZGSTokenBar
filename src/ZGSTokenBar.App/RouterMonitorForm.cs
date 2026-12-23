using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

/// <summary>Native presentation only. All execution, fairness and release decisions belong to Router.</summary>
internal sealed partial class RouterMonitorForm : MonitorPanelForm
{
    private static readonly TimeSpan HistoryRefreshInterval = TimeSpan.FromMinutes(1);
    private const int MaxPageRows = 20;
    private static readonly TimeSpan HistoryRetryInterval = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan HistoryLagRetryInterval = TimeSpan.FromSeconds(2);
    private const string PickDateKey = "pick-date";

    private readonly RouterMonitorClient _client;
    private readonly bool _observe;
    private readonly bool _recordReadFailures;
    private readonly CancellationTokenSource _stop = new();
    private readonly System.Windows.Forms.Timer _timer = new() { Interval = 2000 };

    // Shared project selection and window actions
    private readonly MonitorBrandMark _brand = new() { Width = 104, Height = 28, Margin = Padding.Empty };
    private readonly Label _freshness = Label("连接中", 140);
    private readonly Button _pin;
    private readonly RouterButton _detailsToggle;
    private readonly RouterButton _allProjects, _more;
    private readonly ContextMenuStrip _projectsMenu = new() { ShowImageMargin = false };
    private readonly bool _sharedWorkspace;
    private bool _details;
    internal bool DetailsVisible => _details;
    internal string? TimingSummary => _available && _historyMetrics.TimingSummary.Length > 0
        ? JoinDetails(_historyMetrics.TimingSummary, _historyMetrics.ShareSummary) : null;
    internal string? SelectedSlot => _verifyBoard.SelectedSlotId;

    // Shared layout shell & palette
    private readonly TableLayoutPanel _root;
    private readonly TableLayoutPanel _body = new UiTable() { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 5 };
    private readonly Label _notice = Label("", 760);
    private readonly UiHints _tips;
    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);
    private bool _disposed;
    private long _openStamp;
    private bool _openDataPending;
    private long _openDataStamp;

    internal event EventHandler<string>? HistoryScopeChanged;
    internal bool HistoryFocused => _details && (ActiveControl == _history || _history.ContainsFocus);
    internal int RecentCount => _available ? _history.RowCount : 0;
    internal int? VerifyQueueCount =>
        _available && _verifySupport == VerifySupportState.Supported
        && _verifyObservation is VerifyObservationState.Fresh or VerifyObservationState.Delayed
        && _verifyBoard.Model.Available
            ? _verifyBoard.Model.Queued
            : null;
    internal VerifySupportState VerifySupport => _verifySupport;
    internal VerifyObservationState VerifyObservation => _verifyObservation;
    internal VerifySlotRegistry SlotRegistry => _lastGoodSlotRegistry;
    internal string PrimaryProjectKey => _primaryProjectKey;
    internal bool IsQueueVerifyStale => _queueVerifyStale;
    internal bool IsHistoryLagging => _historyLagging;
    internal string LastHistorySignature => _historySignature;
    internal string LastHistorySnapshotVersion => _historySnapshotVersion;
    [System.ComponentModel.DesignerSerializationVisibility(System.ComponentModel.DesignerSerializationVisibility.Hidden)]
    internal Func<DateTimeOffset> NowUtc { get; set; } = static () => DateTimeOffset.UtcNow;
    [System.ComponentModel.DesignerSerializationVisibility(System.ComponentModel.DesignerSerializationVisibility.Hidden)]
    internal Func<string, bool>? ConfirmControlPrompt { get; set; }
    private bool HasRetainedVerifyView => _verifySupport == VerifySupportState.Supported
        && (_lastGoodVerifyModel is not null || _snapshot is not null);
    private bool IsVerifyObservationStaleOrBlocked => IsVerifyObservationStaleOrBlockedAt(NowUtc());
    private bool IsVerifyObservationStaleOrBlockedAt(DateTimeOffset now)
    {
        if (_verifySupport != VerifySupportState.Supported) return false;
        if (_verifyObservation is VerifyObservationState.Stale or VerifyObservationState.Unavailable or VerifyObservationState.Loading)
            return true;
        if (_lastGoodVerifyOverview is not null)
        {
            var live = VerifyQueue.EvaluateObservation(_lastGoodVerifyOverview, now);
            if (live is not (VerifyObservationState.Fresh or VerifyObservationState.Delayed))
                return true;
        }
        return false;
    }
    internal string WorkspaceStatus => _direct is not null && _project != RouterMonitorClient.AllProjects ? _direct.Headline.Text : _primaryHeadline.Text;
    private const int QueuePreviewRows = 3, HistoryPreviewRows = 4;
    private static readonly Size GlanceSize = new(680, 600);
    private Size? _pinnedSize;
    protected override Size PanelSize
    {
        get
        {
            if (_pinnedSize is { } pinned) return pinned;
            if (!_available && _viewFailureNotice.Length > 0 && !HasRetainedVerifyView) return new(GlanceSize.Width, 158);
            if (_details) return PreferredBodySize;
            if (_snapshot is not null && _primaryLogicalHeight <= 56
                && _snapshot.QueuedCount == 0 && _verifyBoard.Model is { Active: 0, Queued: 0, Blocked: 0 }
                && _verifyBoard.Model.Slots.All(slot => slot.State == "clean"))
                return new(GlanceSize.Width, _history.RowCount == 0 ? 302 : 416);
            return GlanceSize;
        }
    }
    internal RouterHistoryRangeKind HistoryScope => _historyScope;
    internal string CustomHistoryDay => _customHistoryDay;
    internal RouterSnapshot? Snapshot => _snapshot;
    internal string FreshnessText => _freshness.Text;

    public override bool InteractionOpen =>
        _modal || _controlling || _currentMenu.Visible || _overviewMenu.Visible || _projectsMenu.Visible
        || _query.Focused || _kind.DroppedDown || _outcome.DroppedDown || _day.DroppedDown;

    internal RouterMonitorForm(RouterMonitorClient? client = null, bool observe = true, string? initialProject = null)
    {
        _project = initialProject ?? RouterMonitorClient.AllProjects;
        _sharedWorkspace = _project == RouterMonitorClient.AllProjects;
        _details = !_sharedWorkspace;
        _observe = observe;
        _recordReadFailures = client is null && observe;
        _client = client ?? new();
        _tips = new(() => _popoverScale, maxLines: 3);

        SuspendLayout();
        Text = "Router";
        AutoScaleMode = AutoScaleMode.None;
        SetLogicalFont(this, "Microsoft YaHei UI", RouterVisualGeometry.LogicalFontPixels);
        BackColor = RouterVisualPalette.PanelCanvas;
        ForeColor = UiTokens.Text;
        FormBorderStyle = FormBorderStyle.None;
        ClientSize = _details ? PreferredBodySize : GlanceSize;
        StartPosition = FormStartPosition.Manual;
        ShowInTaskbar = false;
        ShowIcon = false;
        TopMost = true;
        DoubleBuffered = true;

        _root = new UiTable { Dock = DockStyle.Fill, Padding = new(12), ColumnCount = 1, RowCount = 3 };
        _root.ColumnStyles.Add(new(SizeType.Percent, 100));
        _root.RowStyles.Add(new(SizeType.Absolute, 38));
        _root.RowStyles.Add(new(SizeType.Percent, 100));
        _root.RowStyles.Add(new(SizeType.Absolute, 0));
        Controls.Add(_root);

        _body.ColumnStyles.Add(new(SizeType.Percent, 100));
        for (var i = 0; i < 4; i++) _body.RowStyles.Add(new(SizeType.Absolute, 0));
        _body.RowStyles.Add(new(SizeType.Percent, 100));
        _allProjects = Button("全部", () => SelectProjectAsync(RouterMonitorClient.AllProjects), RouterButtonKind.Link);
        _allProjects.AccessibleName = "全部项目";
        _allProjects.Margin = new Padding(0, 0, 4, 0);
        _more = IconButton(RouterButtonIcon.More, "更多项目", ShowProjectsAsync);
        BuildWorkspaceSections();
        BuildTables();
        foreach (var grid in new[] { _active, _queue, _history }) grid.BindHints(_tips);
        _tips.Set(_verifyBoard, "");
        _tips.Set(_historyMetrics, "");

        _freshness.TextAlign = ContentAlignment.MiddleRight;
        _pin = IconButton(RouterButtonIcon.Pin, "固定弹层", () => { RequestPinChange(!_pinned); return Task.CompletedTask; });
        _detailsToggle = Button("明细", () => SetDetailsAsync(!_details), RouterButtonKind.Link);
        _detailsToggle.AccessibleName = "显示或收起明细";
        var headerRight = Flow(
            IconButton(RouterButtonIcon.Close, "收起弹层", () => { RequestClose(); return Task.CompletedTask; }),
            _pin,
            IconButton(RouterButtonIcon.Refresh, "刷新", () => RefreshViewAsync(forceHistory: true)),
            _detailsToggle, _freshness);
        headerRight.FlowDirection = FlowDirection.RightToLeft;
        var headerLeft = _sharedWorkspace ? Flow(_brand, _currentMenuButton) : Flow(_brand, _allProjects, _more);
        var header = Header(headerLeft, headerRight, 318);
        header.Margin = new Padding(0, 0, 0, 6);
        _root.Controls.Add(header, 0, 0);

        // Shared logical font setup
        SetLogicalFont(_primaryHeadline, Font.FontFamily.Name, 10.5f, FontStyle.Bold);
        SetLogicalFont(_primaryTask, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(_primaryElapsed, Font.FontFamily.Name, 12, FontStyle.Bold);
        foreach (var label in new[] { _primaryDetail, _primaryAlert, _freshness, _notice, _historySummary })
            SetLogicalFont(label, Font.FontFamily.Name, 10.5f);
        foreach (var label in new[] { _primaryHeading, _queueHeading, _historyHeading })
            SetLogicalFont(label, "Segoe UI", UiTokens.FontBody, FontStyle.Bold);

        _body.Resize += (_, _) => SyncBodyLayout();
        _root.Controls.Add(_body, 0, 1);
        _root.Controls.Add(_notice, 0, 2);

        _timer.Tick += async (_, _) => { if (Visible) await RefreshViewAsync(); };
        _notice.TextChanged += (_, _) =>
        {
            _root.RowStyles[2].Height = _notice.Text.Length == 0 ? 0 : 24 * _popoverScale;
            _tips.Set(_notice, _notice.Text);
        };
        VisibleChanged += (_, _) => { if (!Visible) { _tips.Hide(); CancelSwitch(); } };
        if (observe) VisibleChanged += (_, _) =>
        {
            _presentWarmHistory = Visible && _project == RouterMonitorClient.AllProjects && _historyReadAt != default;
            if (!Visible)
            {
                _timer.Stop();
                CancelPrefetch();
                if (_sharedWorkspace && IsHandleCreated && !Disposing && (_details || _project != RouterMonitorClient.AllProjects))
                    BeginInvoke(new Action(PrepareNextHover));
                return;
            }
            _timer.Start();
            if (!_presentWarmHistory) BeginInvoke(new Action(async () => { if (Visible && !IsDisposed) await RefreshViewAsync(); }));
        };

        ApplyPalette(QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
        UpdateControls();
        ResumeLayout(true);
    }

    public override void SetPinned(bool pinned)
    {
        // Filters, queue changes and drilldowns retain the same anchor and viewport.
        if (!pinned) _pinnedSize = null;
        else if (_pinnedSize is null)
            _pinnedSize = _details ? PreferredBodySize : GlanceSize;
        base.SetPinned(pinned);
        ((RouterButton)_pin).Selected = pinned;
        _pin.AccessibleName = pinned ? "取消固定" : "固定弹层";
        _tips.Set(_pin, pinned ? "取消固定" : "固定后可操作队列与历史");
        UpdateControls();
    }

    internal void MarkOpenRequested(long stamp) { _openStamp = stamp; _openDataStamp = stamp; _openDataPending = true; }

    internal Task WarmInBackgroundAsync()
    {
        if (Visible || _refreshing || _controlling || IsDisposed) return Task.CompletedTask;
        if (_snapshot is not null && (DateTimeOffset.UtcNow - _snapshot.ReceivedAt).TotalSeconds < 30)
            return Task.CompletedTask;
        return RefreshViewAsync(backgroundWarm: true);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        if (_presentWarmHistory && Visible)
        {
            _presentWarmHistory = false;
            BeginInvoke(new Action(async () => await OpenVisiblePageAsync()));
        }
        if (_openStamp != 0)
        {
            var stamp = _openStamp; _openStamp = 0;
            PerfTrace.Note($"router.panel.click-to-paint {System.Diagnostics.Stopwatch.GetElapsedTime(stamp).TotalMilliseconds:0.00}ms");
            void Idle(object? s, EventArgs a)
            {
                Application.Idle -= Idle;
                PerfTrace.Note($"router.panel.click-to-idle {System.Diagnostics.Stopwatch.GetElapsedTime(stamp).TotalMilliseconds:0.00}ms");
            }
            if (PerfTrace.Enabled) Application.Idle += Idle;
        }
    }

    protected override void OnMouseWheel(MouseEventArgs e)
    {
        var point = PointToScreen(e.Location);
        var candidates = _details ? new[] { _active, _queue, _history } : new[] { _active };
        var grid = candidates.FirstOrDefault(table => table.Visible && table.RectangleToScreen(table.ClientRectangle).Contains(point));
        if (grid is null) { base.OnMouseWheel(e); return; }
        grid.PageFromWheel(e.Delta);
        if (e is HandledMouseEventArgs handled) handled.Handled = true;
    }

    private Task OpenVisiblePageAsync()
    {
        if (!Visible || IsDisposed) return Task.CompletedTask;
        if (_project == RouterMonitorClient.AllProjects && _historyReadAt != default)
        {
            var now = DateTimeOffset.UtcNow;
            if (_snapshot is { } shown && _displayedHistoryKey != CurrentHistoryQuery(shown).Key)
                return RefreshViewAsync(forceHistory: true);
            if (_available && _queueReady && _overviewQueue is not null && !_historyDeferredWhileHidden
                && PageRows(_history) == _historyPageSize
                && now - _historyReadAt < HistoryRefreshInterval && _snapshot is { } snapshot && snapshot.IsFresh(now)
                && now - snapshot.ReceivedAt < TimeSpan.FromMilliseconds(_timer.Interval))
            {
                MarkDataReady();
                return Task.CompletedTask;
            }
        }
        return RefreshViewAsync();
    }

    protected override void ApplyPalette(QuotaBackgroundTheme theme)
    {
        _palette = new(RouterVisualPalette.PanelCanvas);
        ApplyMonitorPalette(_palette, _primaryTask, _direct?.Title);
        _query.BackColor = _palette.ElevatedRow;
        _timingSummary.ForeColor = UiTokens.TextSecondary;
        if (_direct is not null) _direct.Time.ForeColor = UiTokens.Info;
        _primaryElapsed.ForeColor = UiTokens.Info;
        _lastBodyLayout = null;
        _verifyBoard.ApplyPalette(_palette);
        _historyMetrics.ApplyPalette(_palette);
        _root.RowStyles[0].Height = 38 * _popoverScale;
        SyncBodyLayout();
        _day.DropDownWidth = (int)Math.Round(212 * _popoverScale);
        SyncHistoryMetricsLayout(performLayout: false);
        _active.Columns["project"]!.Width = (int)Math.Round(92 * _popoverScale);
        _active.Columns["task"]!.DefaultCellStyle.Font = _primaryTask.Font;
        _active.Columns["elapsed"]!.Width = (int)Math.Round(110 * _popoverScale);
        _active.Columns["elapsed"]!.DefaultCellStyle.Font = _primaryElapsed.Font;
        _currentMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.ElevatedRow, _palette.SubtleBorder, _palette.Text, _palette.Muted);
        _currentMenu.Font = Font;
        _overviewMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.ElevatedRow, _palette.SubtleBorder, _palette.Text, _palette.Muted);
        _overviewMenu.Font = Font;
        _projectsMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.ElevatedRow, _palette.SubtleBorder, _palette.Text, _palette.Muted);
        _projectsMenu.Font = Font;
        ApplyDensity();
        if (!_available && _snapshot is not null) _freshness.ForeColor = RouterVisualPalette.State("warning");
    }

    private void PrepareNextHover()
    {
        if (Visible || IsDisposed || Disposing || _controlling || _stop.IsCancellationRequested) return;
        PrepareOverview();
        if (!_queueReady || _historyReadAt == default) _ = RefreshViewAsync(backgroundWarm: true);
    }

    internal void PrepareOverview()
    {
        if (_controlling || IsDisposed) return;
        CancelSwitch();
        var wasDetailed = _details;
        if (wasDetailed) SetDensity(false);
        if ((wasDetailed || _project != RouterMonitorClient.AllProjects) && TryRestoreOverview()) return;
        if (wasDetailed && _project == RouterMonitorClient.AllProjects)
            ResetPages(clearHistoryCache: false);
        if (_project != RouterMonitorClient.AllProjects)
        {
            ResetObservedProject(RouterMonitorClient.AllProjects);
            _primaryHeadline.Text = "读取中";
            _primaryHeadline.Accent = UiTokens.Muted;
            _viewFailureNotice = _notice.Text = "";
            _freshness.ForeColor = UiTokens.Muted;
            _primaryProjectTag.Text = "";
            _primarySingle.Visible = _primaryDetail.Visible = _active.Visible = false;
            if (_verifySupport == VerifySupportState.Supported)
                _verifyBoard.Update(ResolveVerifyBoardModel());
            else
                _verifyBoard.Update(RouterVerifyOverviewModel.Empty);
            _freshness.Visible = true;
            _freshness.Text = "连接中";
        }
        else if (_available && _snapshot is { } last && !last.IsFresh(DateTimeOffset.UtcNow))
        {
            ApplySnapshot(last);
        }
        SyncBodyLayout();
    }

    internal async Task OpenAllHistoryAsync()
    {
        if (_controlling || IsDisposed) return;
        CancelSwitch();
        if (!_pinned) RequestPinChange(true);
        if (_project != RouterMonitorClient.AllProjects)
        {
            await SelectProjectAsync(RouterMonitorClient.AllProjects);
            if (IsDisposed || Switching || _project != RouterMonitorClient.AllProjects) return;
        }
        _kind.SelectedIndex = _outcome.SelectedIndex = 0;
        _query.Clear();
        _customHistoryDay = "all";
        _historyScope = RouterHistoryRangeKind.All;
        _historyOffset = 0;
        SyncHistoryScopeButtons();
        var alreadyExpanded = _details;
        if (!alreadyExpanded) await SetDetailsAsync(true);
        if (_snapshot is null) await RefreshViewAsync();
        else if (alreadyExpanded && !TryShowCachedPage()) await Task.WhenAll(HistoryAsync(), _queueReady && _queuePageSize == PageRows(_queue)
            ? Task.CompletedTask : RefreshQueueAsync());
        if (!IsDisposed && Visible && _pinned) _history.Focus();
    }

    internal async Task ShowOverviewAsync()
    {
        if (_controlling || IsDisposed) return;
        CancelSwitch();
        if (_details) await SetDetailsAsync(false);
        if (_project != RouterMonitorClient.AllProjects) await SelectProjectAsync(RouterMonitorClient.AllProjects);
        if (_snapshot is null || !_queueReady || _historyReadAt == default) await RefreshViewAsync();
        if (!IsDisposed && Visible && _pinned) _detailsToggle.Focus();
    }

    private void UpdateControls()
    {
        var now = NowUtc();
        var snapshotFresh = _pinned && _available && !_controlling && !Switching && !_instanceSyncPending
            && _snapshot?.IsFresh(now) == true
            && !IsVerifyObservationStaleOrBlockedAt(now);
        var fresh = snapshotFresh && _snapshot?.ProjectKey != RouterMonitorClient.AllProjects;
        var current = fresh && RouterJson.IsHex(RouterJson.Text(_snapshot!.View, "requestId"), 32);
        _currentMenuButton.Enabled = current;
        _currentMenuButton.Visible = _details && _project != RouterMonitorClient.AllProjects && _pinned;
        _overviewMenuButton.Visible = _project == RouterMonitorClient.AllProjects && _pinned && _primaryProjectKey.Length > 0 && _details;
        _cancel.Enabled = _release.Enabled = current;
        var primary = _snapshot is null ? default : RouterJson.Field(RouterJson.Field(_snapshot.View, "resourceRecovery"), "primary");
        _nativeStop.Enabled = current && primary.ValueKind == JsonValueKind.Object;
        _nativeStop.Text = RouterJson.Text(primary, "label", "停止并收尾");

        // Overview primary workspace menu
        var primaryControllable = _project == RouterMonitorClient.AllProjects && snapshotFresh
            && RouterJson.IsHex(_primaryProjectKey, 64)
            && _primaryView.ValueKind == JsonValueKind.Object
            && RouterJson.IsHex(RouterJson.Text(_primaryView, "requestId"), 32);
        _overviewMenuButton.Enabled = primaryControllable;
        _overviewCancel.Enabled = _overviewRelease.Enabled = primaryControllable;
        var overviewRecovery = _primaryView.ValueKind == JsonValueKind.Object
            ? RouterJson.Field(RouterJson.Field(_primaryView, "resourceRecovery"), "primary")
            : default;
        _overviewStop.Enabled = primaryControllable && overviewRecovery.ValueKind == JsonValueKind.Object;
        _overviewStop.Text = RouterJson.Text(overviewRecovery, "label", "停止并收尾");

        var row = _queue.SelectedRows.Count == 0 ? default : _queue.SelectedRows[0].Tag is JsonElement element ? element : default;
        _queueCancel.Enabled = _details && fresh && _queueReady && !_queueLoading && !_queueVerifyStale
            && row.ValueKind == JsonValueKind.Object
            && _project != RouterMonitorClient.AllProjects && !VerifyQueue.IsPoolRow(row);
        _top.Enabled = _up.Enabled = _queueCancel.Enabled && RouterJson.Integer(row, "rank") > 1;
        _down.Enabled = _queueCancel.Enabled && !RouterJson.Boolean(row, "last");
        if (_details)
        {
            _top.Visible = _up.Visible = _down.Visible = _queueCancel.Visible = _queueTotal > 0
                && _project != RouterMonitorClient.AllProjects && !VerifyQueue.IsPoolRow(row);
            _queuePrevious.Visible = _queueNext.Visible = _queuePage.Visible = _queueTotal > _queuePageSize;
            _historyPrevious.Visible = _historyNext.Visible = _historyPage.Visible = _historyTotal > _historyPageSize;
        }
        _queuePrevious.Enabled = _available && _queueReady && _queueOffset > 0;
        _queueNext.Enabled = _available && _queueReady && _queueOffset + _queuePageSize < _queueTotal;
        _historyPrevious.Enabled = _available && _historyOffset > 0;
        _historyNext.Enabled = _available && _historyOffset + _historyPageSize < _historyTotal;
        _filterToggle.Enabled = _pinned && !_controlling && !Switching;
        var canExport = _available && !_controlling && !Switching && _project != RouterMonitorClient.AllProjects;
        _export.Enabled = canExport;
        _tips.Set(_export, _project == RouterMonitorClient.AllProjects ? "导出 CSV（请先选择单个项目）" : "导出 CSV");
        _historyToday.Enabled = _historyAll.Enabled = !_controlling && !Switching;
        _more.Enabled = _detailsToggle.Enabled = !_controlling;
        _primaryProjectTag.Enabled = !_controlling;
        _allProjects.Enabled = !_controlling;
        _allProjects.Selected = _project == RouterMonitorClient.AllProjects;
        SetFilterInputsEnabled(_pinned && !Switching);
    }

    private void SetFilterInputsEnabled(bool enabled) =>
        _query.Enabled = _kind.Enabled = _outcome.Enabled = _day.Enabled = enabled;

    private static string Selected(DataGridView grid) => grid.SelectedRows.Count > 0 && grid.SelectedRows[0].Tag is JsonElement row ? RouterJson.Text(row, "id") : "";
    private static string Key(ComboBox combo) => (combo.SelectedItem as Choice)?.Key ?? "all";
    private static void Options(ComboBox combo, (string Key, string Text)[] choices) { combo.Items.Clear(); combo.Items.AddRange(choices.Select(c => new Choice(c.Key, c.Text)).ToArray()); combo.SelectedIndex = 0; }

    private static void SyncChoices(ComboBox combo, IReadOnlyList<(string Key, string Text)> choices, string selectedKey)
    {
        var unchanged = combo.Items.Count == choices.Count;
        if (unchanged)
        {
            for (var i = 0; i < choices.Count; i++)
            {
                if (combo.Items[i] is not Choice c || c.Key != choices[i].Key || c.Text != choices[i].Text)
                {
                    unchanged = false;
                    break;
                }
            }
        }
        if (!unchanged)
        {
            combo.BeginUpdate();
            try
            {
                combo.Items.Clear();
                combo.Items.AddRange(choices.Select(c => new Choice(c.Key, c.Text)).ToArray());
            }
            finally { combo.EndUpdate(); }
        }
        Choice? target = null;
        foreach (var item in combo.Items)
        {
            if (item is Choice c && c.Key == selectedKey) { target = c; break; }
        }
        target ??= combo.Items.Count > 0 ? combo.Items[0] as Choice : null;
        if (!Equals(combo.SelectedItem, target)) combo.SelectedItem = target;
    }

    private static ComboBox Combo(int width) => new RouterCombo { Width = width };
    private static Label Label(string text, int width) => new MonitorLabel { Text = text, Width = width, Height = 26, UseMnemonic = false, TextAlign = ContentAlignment.MiddleLeft };
    private static FlowLayoutPanel Flow(params Control[] children) { var flow = new UiFlow { Dock = DockStyle.Fill, Margin = Padding.Empty, WrapContents = false, AutoScroll = false }; flow.Controls.AddRange(children); return flow; }
    private static RouterSurface Section(string title) => RouterSurface.Section(title);
    private static TableLayoutPanel Header(Control left, Control right, int rightWidth) => CreateHeader(left, right, rightWidth);
    private static ToolStripMenuItem MenuItem(string text, Func<Task> action)
    { var item = new ToolStripMenuItem(text); item.Click += async (_, _) => await action(); return item; }
    private int PageRows(RouterGrid grid)
    {
        var limit = _details ? MaxPageRows : grid == _history ? HistoryPreviewRows : QueuePreviewRows;
        return Math.Clamp((grid.ClientSize.Height - (grid.ColumnHeadersVisible ? grid.ColumnHeadersHeight : 0) - 2) /
            Math.Max(1, (int)Math.Round(UiTokens.RowHeight * _popoverScale)), 1, limit);
    }
    private static string PageLabel(int offset, int total, int size) => total == 0 ? "" : $"{offset / size + 1}/{(total + size - 1) / size}";
    private static RouterButton Button(string text, Func<Task> action, RouterButtonKind kind = RouterButtonKind.Quiet)
    { var button = new RouterButton { Text = text, AccessibleName = text, Kind = kind }; button.Click += async (_, _) => await action(); return button; }
    private RouterButton IconButton(RouterButtonIcon icon, string label, Func<Task> action)
    { var button = Button(label, action); button.Icon = icon; button.AutoSize = true; _tips.Set(button, label); return button; }

    private static void Align(DataGridViewColumn column, DataGridViewContentAlignment alignment)
    {
        column.DefaultCellStyle.Alignment = alignment;
        column.HeaderCell.Style.Alignment = alignment;
    }

    private static DataGridViewTextBoxColumn Column(string name, string title, int width) => new() { Name = name, HeaderText = title, FillWeight = width, MinimumWidth = 50, SortMode = DataGridViewColumnSortMode.NotSortable };

    private static RouterGrid Grid() => new()
    {
        Dock = DockStyle.Fill, ReadOnly = true, AllowUserToAddRows = false, AllowUserToDeleteRows = false,
        AllowUserToResizeRows = false, RowHeadersVisible = false, MultiSelect = false, SelectionMode = DataGridViewSelectionMode.FullRowSelect,
        AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.Fill, BorderStyle = BorderStyle.None,
        CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal, ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None,
        ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing,
        EnableHeadersVisualStyles = false, ColumnHeadersDefaultCellStyle = new() { BackColor = UiPalette.Slate800, ForeColor = UiPalette.Slate300, Padding = new Padding(4) },
        DefaultCellStyle = new() { BackColor = Color.FromArgb(22, 30, 42), ForeColor = Color.FromArgb(229, 234, 243), SelectionBackColor = Color.FromArgb(42, 62, 89), SelectionForeColor = Color.White, Padding = new Padding(4) },
        AutoSizeRowsMode = DataGridViewAutoSizeRowsMode.None, ScrollBars = ScrollBars.None,
    };

    protected override void Dispose(bool disposing)
    {
        if (disposing && !_disposed)
        {
            _disposed = true; _timer.Stop(); _timer.Dispose(); _stop.Cancel();
            _prefetchRequest?.Dispose(); _historyRequest?.Dispose(); _queueRequest?.Dispose(); _stop.Dispose(); _client.Dispose();
            _tips.Dispose();
            _currentMenu.Dispose();
            _overviewMenu.Dispose();
            _projectsMenu.Dispose();
        }
        base.Dispose(disposing);
    }

    private sealed record Choice(string Key, string Text) { public override string ToString() => Text; }
}
