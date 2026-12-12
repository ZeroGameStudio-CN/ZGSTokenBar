using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal enum RouterMonitorTab { Overview, QueueAndHistory }

/// <summary>Native presentation only. All execution, fairness and release decisions belong to Router.</summary>
internal sealed partial class RouterMonitorForm : MonitorPanelForm
{
    private static readonly TimeSpan HistoryRefreshInterval = TimeSpan.FromMinutes(1);
    private const int MaxPageRows = 20;
    private static readonly TimeSpan HistoryRetryInterval = TimeSpan.FromSeconds(10);
    private const string PickDateKey = "pick-date";

    private readonly RouterMonitorClient _client;
    private readonly bool _observe;
    private readonly bool _recordReadFailures;
    private readonly CancellationTokenSource _stop = new();
    private readonly System.Windows.Forms.Timer _timer = new() { Interval = 2000 };

    // Top bar & 2-tab switcher
    private readonly MonitorBrandMark _brand = new() { Width = 104, Height = 28, Margin = Padding.Empty };
    private readonly RouterButton _tabOverview;
    private readonly RouterButton _tabDetails;
    private readonly RouterSurface _tabStrip;
    private readonly Label _freshness = Label("连接中", 140);
    private readonly Button _pin;

    // Shared layout shell & palette
    private readonly TableLayoutPanel _root;
    private readonly Panel _pageHost = new() { Dock = DockStyle.Fill, Margin = Padding.Empty };
    private readonly Label _notice = Label("", 760);
    private readonly ToolTip _tips = new() { InitialDelay = 450, ReshowDelay = 150, AutoPopDelay = 12000 };
    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);
    private RouterMonitorTab _activeTab;
    private bool _disposed;
    private long _openStamp;
    private bool _openDataPending;
    private long _openDataStamp;

    internal event EventHandler<string>? HistoryScopeChanged;
    internal RouterMonitorTab ActiveTab => _activeTab;
    internal int RecentCount => _recentFeed.Items.Count;
    internal int? VerifyQueueCount => _verifyBoard.Model.Available ? _verifyBoard.Model.Queued : null;
    internal string WorkspaceStatus => _primaryHeadline.Text;
    protected override Size PanelSize
    {
        get
        {
            if (_activeTab != RouterMonitorTab.Overview) return PreferredBodySize;
            if (!_available && _viewFailureNotice.Length > 0) return new(672, 158);
            if (_snapshot is null || _verifyBoard.ExpandedSlotId is not null) return new(672, 552);
            // Reserve space for a stable number of recent rows, independent of incoming traffic.
            var hasPool = _verifyBoard.Model.Available && _verifyBoard.Model.Slots.Count > 0;
            var quiet = _primaryLogicalHeight <= 56 && _verifyBoard.Model is { Active: 0, Queued: 0, Blocked: 0 }
                && _verifyBoard.Model.Slots.All(slot => slot.State == "clean");
            return new(672, (hasPool, quiet) switch
            {
                (true, false) => 552,
                (true, true) => _recentFeed.Items.Count == 0 ? 388 : 464,
                (false, false) => 432,
                _ => _recentFeed.Items.Count == 0 ? 292 : 348,
            });
        }
    }
    internal RouterHistoryRangeKind HistoryScope => _historyScope;
    internal string CustomHistoryDay => _customHistoryDay;
    internal RouterSnapshot? Snapshot => _snapshot;
    internal string FreshnessText => _freshness.Text;

    public override bool InteractionOpen =>
        _modal || _controlling || _currentMenu.Visible || _overviewMenu.Visible || _projectPicker.DroppedDown
        || _query.Focused || _kind.DroppedDown || _outcome.DroppedDown || _day.DroppedDown;

    internal RouterMonitorForm(RouterMonitorClient? client = null, bool observe = true, string? initialProject = null)
    {
        _project = initialProject ?? RouterMonitorClient.AllProjects;
        _activeTab = initialProject is { Length: > 0 } && initialProject != RouterMonitorClient.AllProjects
            ? RouterMonitorTab.QueueAndHistory
            : RouterMonitorTab.Overview;
        _observe = observe;
        _recordReadFailures = client is null && observe;
        _client = client ?? new();

        SuspendLayout();
        Text = "Router";
        AutoScaleMode = AutoScaleMode.None;
        SetLogicalFont(this, "Microsoft YaHei UI", RouterVisualGeometry.LogicalFontPixels);
        BackColor = RouterVisualPalette.PanelCanvas;
        ForeColor = UiTokens.Text;
        FormBorderStyle = FormBorderStyle.None;
        ClientSize = PreferredBodySize;
        StartPosition = FormStartPosition.Manual;
        ShowInTaskbar = false;
        ShowIcon = false;
        TopMost = true;
        DoubleBuffered = true;

        _root = new TableLayoutPanel { Dock = DockStyle.Fill, Padding = new(12), ColumnCount = 1, RowCount = 3 };
        _root.ColumnStyles.Add(new(SizeType.Percent, 100));
        _root.RowStyles.Add(new(SizeType.Absolute, 38));
        _root.RowStyles.Add(new(SizeType.Percent, 100));
        _root.RowStyles.Add(new(SizeType.Absolute, 0));
        Controls.Add(_root);

        // Top Navigation Bar: Brand + 2-Tab Switcher + Freshness/Controls
        _freshness.Width = 140;
        _freshness.TextAlign = ContentAlignment.MiddleRight;
        _tabOverview = Button("总览", () => SelectTabAsync(RouterMonitorTab.Overview));
        _tabOverview.AccessibleName = "切换视图 总览";
        _tabOverview.Margin = new Padding(1, 0, 1, 0);
        _tabDetails = Button("队列与历史", () => SelectTabAsync(RouterMonitorTab.QueueAndHistory));
        _tabDetails.AccessibleName = "切换视图 队列与历史";
        _tips.SetToolTip(_tabDetails, "数字为当前范围的待调度任务数，不含验证提交队列");
        _tabDetails.Margin = new Padding(1, 0, 1, 0);
        var tabFlow = Flow(_tabOverview, _tabDetails);
        tabFlow.Dock = DockStyle.Fill;
        tabFlow.AutoSize = true;
        _tabStrip = new RouterSurface
        {
            Input = true,
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            Padding = new Padding(3, 2, 3, 2),
            Margin = new Padding(8, 1, 0, 1),
            AccessibleName = "视图切换",
        };
        _tabStrip.Controls.Add(tabFlow);
        _pin = IconButton(RouterButtonIcon.Pin, "固定弹层", () => { RequestPinChange(!_pinned); return Task.CompletedTask; });
        var headerRight = Flow(
            _freshness,
            IconButton(RouterButtonIcon.Refresh, "刷新", () => RefreshViewAsync(forceHistory: true)),
            _pin,
            IconButton(RouterButtonIcon.Close, "收起弹层", () => { RequestClose(); return Task.CompletedTask; }));
        var header = Header(Flow(_brand, _tabStrip), headerRight, 240);
        header.Margin = new Padding(0, 0, 0, 6);
        _root.Controls.Add(header, 0, 0);

        BuildOverviewPage();
        BuildDetailsPage();

        // Shared logical font setup
        SetLogicalFont(_headline, Font.FontFamily.Name, 10.5f, FontStyle.Bold);
        SetLogicalFont(_primaryHeadline, Font.FontFamily.Name, 10.5f, FontStyle.Bold);
        SetLogicalFont(_task, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(_primaryTask, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(_metrics, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(_primaryElapsed, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(_primaryProjectTag, "Segoe UI", 10.5f, FontStyle.Bold);
        foreach (var label in new[] { _detail, _source, _primaryDetail, _primaryAlert, _projectPickerHint, _freshness, _notice, _historySummary })
            SetLogicalFont(label, Font.FontFamily.Name, 10.5f);
        foreach (var label in new[] { _primaryHeading, _currentHeading, _queueHeading, _historyHeading })
            SetLogicalFont(label, "Segoe UI", UiTokens.FontBody, FontStyle.Bold);

        _pageHost.Controls.Add(_overviewPage);
        _pageHost.Controls.Add(_detailsPage);
        _pageHost.Resize += (_, _) => { if (!IsDisposed && !Disposing) SyncOverviewLayout(); };
        Resize += (_, _) => { if (!IsDisposed && !Disposing) SyncOverviewLayout(); };
        _root.Controls.Add(_pageHost, 0, 1);
        _root.Controls.Add(_notice, 0, 2);

        _timer.Tick += async (_, _) => { if (Visible) await RefreshViewAsync(); };
        _notice.TextChanged += (_, _) =>
        {
            _root.RowStyles[2].Height = _notice.Text.Length == 0 ? 0 : 24 * _popoverScale;
            _tips.SetToolTip(_notice, _notice.Text);
        };
        if (observe) VisibleChanged += (_, _) =>
        {
            _presentWarmHistory = Visible && !_pinned && _project == RouterMonitorClient.AllProjects && _historyReadAt != default;
            if (!Visible) { _timer.Stop(); return; }
            _timer.Start();
            if (!_presentWarmHistory) BeginInvoke(new Action(async () => { if (Visible && !IsDisposed) await RefreshViewAsync(); }));
        };

        SyncActiveTabVisibility(performLayout: false);
        SyncDetailsLayout(performLayout: false);
        UpdateControls();
        ApplyPalette(QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette));
        ResumeLayout(true);
    }

    public override void SetPinned(bool pinned)
    {
        base.SetPinned(pinned);
        ((RouterButton)_pin).Selected = pinned;
        _pin.AccessibleName = pinned ? "取消固定" : "固定弹层";
        _tips.SetToolTip(_pin, pinned ? "取消固定" : "固定后可操作队列与历史");
        UpdateControls();
        if (pinned && Visible) Activate();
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
        var candidates = _activeTab == RouterMonitorTab.Overview
            ? new[] { _active }
            : new[] { _queue, _history };
        var grid = candidates.FirstOrDefault(table => table.Visible && table.RectangleToScreen(table.ClientRectangle).Contains(point));
        if (grid is null) { base.OnMouseWheel(e); return; }
        grid.PageFromWheel(e.Delta);
        if (e is HandledMouseEventArgs handled) handled.Handled = true;
    }

    private Task OpenVisiblePageAsync()
    {
        if (!Visible || IsDisposed) return Task.CompletedTask;
        if (!_pinned && _project == RouterMonitorClient.AllProjects && _historyReadAt != default)
        {
            if (_activeTab == RouterMonitorTab.QueueAndHistory)
            {
                _history.Update();
                _historyMetrics.Update();
            }
            var now = DateTimeOffset.UtcNow;
            if (_available && _queueReady && !_historyDeferredWhileHidden
                && (_activeTab == RouterMonitorTab.Overview || PageRows(_history) == _historyPageSize)
                && now - _historyReadAt < HistoryRefreshInterval && _snapshot is { } snapshot && snapshot.IsFresh(now)
                && now - snapshot.ReceivedAt < TimeSpan.FromMilliseconds(_timer.Interval))
                return Task.CompletedTask;
        }
        return RefreshViewAsync();
    }

    protected override void ApplyPalette(QuotaBackgroundTheme theme)
    {
        _palette = new(RouterVisualPalette.PanelCanvas);
        ApplyMonitorPalette(_palette, _task, _primaryTask);
        _query.BackColor = _palette.ElevatedRow;
        _metrics.ForeColor = UiTokens.Info;
        _primaryElapsed.ForeColor = UiTokens.Info;
        _primaryProjectTag.ForeColor = UiTokens.Accent;
        _verifyBoard.ApplyPalette(_palette);
        _recentFeed.ApplyPalette(_palette);
        _historyMetrics.ApplyPalette(_palette);
        _root.RowStyles[0].Height = 38 * _popoverScale;
        SyncOverviewLayout(performLayout: false);
        SyncDetailsLayout(performLayout: false);
        EnsureDetailsLaidOut();
        if (_historyMetrics.DesiredLogicalHeight > 0)
        {
            var compact = IsCompactMetricsViewport();
            _historyMetrics.Update(_historyMetrics.Data, compact, _historyMetrics.AccessibleDescription ?? "");
        }
        SyncHistoryMetricsLayout(performLayout: false);
        _historyBody.RowStyles[2].Height = _filtersVisible ? 34 * _popoverScale : 0;
        _active.Columns["project"]!.Width = (int)Math.Round(92 * _popoverScale);
        _active.Columns["task"]!.DefaultCellStyle.Font = _primaryTask.Font;
        _active.Columns["elapsed"]!.Width = (int)Math.Round(110 * _popoverScale);
        _active.Columns["elapsed"]!.DefaultCellStyle.Font = _primaryElapsed.Font;
        _currentMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.ElevatedRow, _palette.SubtleBorder, _palette.Text, _palette.Muted);
        _currentMenu.Font = Font;
        _overviewMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.ElevatedRow, _palette.SubtleBorder, _palette.Text, _palette.Muted);
        _overviewMenu.Font = Font;
        if (!_available && _snapshot is not null) _freshness.ForeColor = RouterVisualPalette.State("warning");
    }

    private void SyncActiveTabVisibility(bool performLayout = true)
    {
        var overview = _activeTab == RouterMonitorTab.Overview;
        _tabOverview.Selected = overview;
        _tabDetails.Selected = !overview;
        _overviewPage.Visible = overview;
        _detailsPage.Visible = !overview;
        FitPanel();
        if (performLayout)
        {
            _pageHost.PerformLayout();
            (overview ? _overviewPage : _detailsPage).PerformLayout();
        }
    }

    // A new hover or an explicit Overview selection returns to global scope. Geometry refreshes never do.
    internal void PrepareOverview()
    {
        if (_controlling || IsDisposed) return;
        if (_verifyBoard.ExpandedSlotId is { } slot) _verifyBoard.ToggleSlot(slot);
        _activeTab = RouterMonitorTab.Overview;
        if (_project != RouterMonitorClient.AllProjects)
        {
            ResetObservedProject(RouterMonitorClient.AllProjects);
            _primaryHeadline.Text = "读取中";
            _primaryHeadline.Accent = UiTokens.Muted;
            _viewFailureNotice = _notice.Text = "";
            _freshness.ForeColor = UiTokens.Muted;
            _primaryProjectTag.Text = "";
            _primarySingle.Visible = _active.Visible = _primaryQueueBadge.Visible = false;
            _verifyBoard.Update(RouterVerifyOverviewModel.Empty);
            _tabDetails.BadgeText = "";
            _freshness.Text = "连接中";
        }
        else if (_available && _snapshot is { } last && !last.IsFresh(DateTimeOffset.UtcNow))
        {
            ApplySnapshot(last);
        }
        SyncActiveTabVisibility();
    }

    internal async Task OpenAllHistoryAsync()
    {
        if (_controlling || IsDisposed) return;
        _kind.SelectedIndex = _outcome.SelectedIndex = 0;
        _query.Clear();
        _customHistoryDay = "all";
        _historyScope = RouterHistoryRangeKind.All;
        _queueOffset = _historyOffset = 0;
        SyncHistoryScopeButtons();
        if (_project != RouterMonitorClient.AllProjects)
        {
            await SelectProjectAsync(RouterMonitorClient.AllProjects);
            return;
        }
        if (!_pinned) RequestPinChange(true);
        _activeTab = RouterMonitorTab.QueueAndHistory;
        SyncActiveTabVisibility();
        SyncDetailsLayout();
        if (_snapshot is null) await RefreshViewAsync();
        else await Task.WhenAll(RefreshQueueAsync(), HistoryAsync());
        UpdateControls();
    }

    internal async Task SelectTabAsync(RouterMonitorTab tab)
    {
        if (_controlling || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        if (_activeTab == tab) return;

        if (tab == RouterMonitorTab.Overview)
        {
            PrepareOverview();
            if (_snapshot is null) await RefreshViewAsync();
            else if (_available) ApplyOverviewSections(_snapshot, _snapshot.IsFresh(DateTimeOffset.UtcNow));
            UpdateControls();
            return;
        }

        _activeTab = RouterMonitorTab.QueueAndHistory;
        SyncActiveTabVisibility();
        SyncDetailsLayout();
        if (_snapshot is not null)
        {
            var needQueue = !_queueReady || PageRows(_queue) != _queuePageSize;
            var needHistory = _historyReadAt == default || PageRows(_history) != _historyPageSize;
            if (needQueue || needHistory)
            {
                await Task.WhenAll(
                    needQueue ? RefreshQueueAsync() : Task.CompletedTask,
                    needHistory ? HistoryAsync() : Task.CompletedTask);
            }
        }
        UpdateControls();
    }

    private void UpdateControls()
    {
        var snapshotFresh = _pinned && _available && !_controlling && _snapshot?.IsFresh(DateTimeOffset.UtcNow) == true;
        var fresh = snapshotFresh && _snapshot?.ProjectKey != RouterMonitorClient.AllProjects;
        var current = fresh && RouterJson.IsHex(RouterJson.Text(_snapshot!.View, "requestId"), 32);
        _currentMenuButton.Enabled = current;
        _cancel.Enabled = _release.Enabled = current;
        var primary = _snapshot is null ? default : RouterJson.Field(RouterJson.Field(_snapshot.View, "resourceRecovery"), "primary");
        _nativeStop.Enabled = current && primary.ValueKind == JsonValueKind.Object;
        _nativeStop.Text = RouterJson.Text(primary, "label", "停止并收尾");

        // Overview primary workspace menu
        var primaryControllable = _activeTab == RouterMonitorTab.Overview && snapshotFresh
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
        _queueCancel.Enabled = fresh && _queueReady && !_queueLoading && row.ValueKind == JsonValueKind.Object;
        _top.Enabled = _up.Enabled = _queueCancel.Enabled && RouterJson.Integer(row, "rank") > 1;
        _down.Enabled = _queueCancel.Enabled && !RouterJson.Boolean(row, "last");
        _top.Visible = _up.Visible = _down.Visible = _queueCancel.Visible = _queueTotal > 0 && _project != RouterMonitorClient.AllProjects;
        _queuePrevious.Visible = _queueNext.Visible = _queuePage.Visible = _queueTotal > _queuePageSize;
        _queuePrevious.Enabled = _available && _queueReady && _queueOffset > 0;
        _queueNext.Enabled = _available && _queueReady && _queueOffset + _queuePageSize < _queueTotal;
        _historyPrevious.Enabled = _available && _historyOffset > 0;
        _historyNext.Enabled = _available && _historyOffset + _historyPageSize < _historyTotal;
        _filterToggle.Enabled = _pinned && !_controlling;
        var canExport = _available && !_controlling && _project != RouterMonitorClient.AllProjects;
        _export.Enabled = canExport;
        SetTip(_export, _project == RouterMonitorClient.AllProjects ? "导出 CSV（请先选择单个项目）" : "导出 CSV");
        _historyToday.Enabled = _historyAll.Enabled = !_controlling;
        _tabOverview.Enabled = _tabDetails.Enabled = !_controlling;
        _projectPicker.Enabled = !_controlling;
        _backToAllButton.Enabled = !_controlling;
        _query.Enabled = _kind.Enabled = _outcome.Enabled = _day.Enabled = _pinned;
    }

    private void SetTip(Control control, string text)
    {
        if (_tips.GetToolTip(control) != text) _tips.SetToolTip(control, text);
    }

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
    private static Label Label(string text, int width) => new() { Text = text, Width = width, Height = 31, AutoEllipsis = true, TextAlign = ContentAlignment.MiddleLeft };
    private static FlowLayoutPanel Flow(params Control[] children) { var flow = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, WrapContents = false, AutoScroll = false }; flow.Controls.AddRange(children); return flow; }
    private static RouterSurface Section(string title) => RouterSurface.Section(title);
    private static TableLayoutPanel Header(Control left, Control right, int rightWidth) => CreateHeader(left, right, rightWidth);
    private static ToolStripMenuItem MenuItem(string text, Func<Task> action)
    { var item = new ToolStripMenuItem(text); item.Click += async (_, _) => await action(); return item; }
    private int PageRows(RouterGrid grid) => Math.Clamp((grid.ClientSize.Height - (grid.ColumnHeadersVisible ? grid.ColumnHeadersHeight : 0) - 2) /
        Math.Max(1, (int)Math.Round(26 * _popoverScale)), 1, MaxPageRows);
    private static string PageLabel(int offset, int total, int size) => total == 0 ? "" : $"{offset / size + 1}/{(total + size - 1) / size}";
    private static RouterButton Button(string text, Func<Task> action, RouterButtonKind kind = RouterButtonKind.Quiet)
    { var button = new RouterButton { Text = text, AccessibleName = text, Kind = kind }; button.Click += async (_, _) => await action(); return button; }
    private RouterButton IconButton(RouterButtonIcon icon, string label, Func<Task> action)
    { var button = Button(label, action); button.Icon = icon; button.AutoSize = true; _tips.SetToolTip(button, label); return button; }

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
        }
        base.Dispose(disposing);
    }

    private sealed record Choice(string Key, string Text) { public override string ToString() => Text; }
}
