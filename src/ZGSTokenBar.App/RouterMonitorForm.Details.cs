using System.Globalization;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed partial class RouterMonitorForm
{
    private FlowLayoutPanel _scopeFlow = null!;
    private TableLayoutPanel _historyHeader = null!;
    private FlowLayoutPanel _historyActions = null!;
    private readonly Label _timingSummary = Label("", 340);
    private RouterSurface _queueSection = null!, _historySection = null!;
    private bool _layingOutBody, _inlineQueue;
    private readonly Label _queueEmpty = Label("暂无排队任务", 210);
    private RouterButton _scopeButton = null!;
    private RouterSurface _currentSection = null!;
    private readonly RouterStatusBadge _headline = new() { Text = "读取中", Margin = Padding.Empty };
    private readonly Label _metrics = Label("", 420);
    private readonly Label _task = Label("", 760);
    private readonly Label _detail = Label("", 760);
    private readonly Label _source = Label("", 760);
    private readonly Label _queuePage = Label("", 180);
    private readonly Label _historyPage = Label("", 180);
    private readonly RouterGrid _queue = Grid();
    private readonly RouterGrid _history = Grid();
    private readonly ComboBox _kind = Combo(110), _outcome = Combo(110), _day = Combo(135);
    private readonly TextBox _query = new() { Width = 190, MaxLength = 160, PlaceholderText = "搜索任务或对话" };
    private ToolStripMenuItem _cancel = null!, _release = null!, _nativeStop = null!;
    private Button _queueCancel = null!, _top = null!, _up = null!, _down = null!, _currentMenuButton = null!, _filterToggle = null!, _export = null!, _queuePrevious = null!, _queueNext = null!, _historyPrevious = null!, _historyNext = null!;
    private RouterButton _historyToday = null!, _historyAll = null!;
    private readonly ContextMenuStrip _currentMenu = new() { ShowImageMargin = false };
    private TableLayoutPanel _summary = null!;
    private TableLayoutPanel _singleTask = null!;
    private FlowLayoutPanel _filters = null!;
    private readonly Label _currentHeading = Label("当前", 52), _queueHeading = Label("排队", 120), _historyHeading = Label("历史", 40), _historySummary = Label("", 260);
    private readonly RouterHistoryMetricsStrip _historyMetrics = new() { Dock = DockStyle.Fill, Margin = new Padding(0, 0, 0, 4), Visible = false };
    private TableLayoutPanel _historyBody = null!;

    private void BuildTables()
    {
        _scopeButton = Button("", () => SelectProjectAsync(RouterMonitorClient.AllProjects), RouterButtonKind.Link);
        _scopeButton.AccessibleName = "清除项目筛选";
        _scopeButton.Selected = true;
        _scopeButton.Visible = false;

        _currentHeading.Height = 25; _queueHeading.Height = 30; _historyHeading.Height = _historySummary.Height = 28;
        _currentHeading.Margin = _queueHeading.Margin = _historyHeading.Margin = _historySummary.Margin = Padding.Empty;
        _metrics.TextAlign = ContentAlignment.MiddleRight;
        _task.Dock = _detail.Dock = _source.Dock = _notice.Dock = _metrics.Dock = DockStyle.Fill;
        _task.Margin = _detail.Margin = _source.Margin = _metrics.Margin = Padding.Empty;

        _summary = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        _summary.ColumnStyles.Add(new(SizeType.Percent, 100));
        _summary.RowStyles.Add(new(SizeType.Absolute, 26));
        _summary.RowStyles.Add(new(SizeType.Percent, 100));
        _currentMenuButton = IconButton(RouterButtonIcon.More, "当前任务操作", () =>
        {
            _currentMenu.Show(_currentMenuButton, new Point(0, _currentMenuButton.Height));
            return Task.CompletedTask;
        });
        _currentMenuButton.Visible = _project != RouterMonitorClient.AllProjects;
        _nativeStop = MenuItem("停止并收尾", () => CurrentControlAsync("stop"));
        _cancel = MenuItem("请求取消", () => CurrentControlAsync("cancel"));
        _release = MenuItem("复检清理", () => CurrentControlAsync("release"));
        _currentMenu.Items.AddRange([_nativeStop, _cancel, _release]);

        var currentActions = _sharedWorkspace ? Flow() : Flow(_currentMenuButton);
        currentActions.FlowDirection = FlowDirection.RightToLeft;
        _summary.Controls.Add(Header(Flow(_currentHeading, _headline), currentActions, 120), 0, 0);

        _singleTask = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 3 };
        _singleTask.ColumnStyles.Add(new(SizeType.Percent, 100));
        _singleTask.RowStyles.Add(new(SizeType.Absolute, 22));
        _singleTask.RowStyles.Add(new(SizeType.Absolute, 18));
        _singleTask.RowStyles.Add(new(SizeType.Percent, 100));
        _singleTask.Controls.Add(Header(_task, _metrics, 138), 0, 0);
        _singleTask.Controls.Add(_detail, 0, 1);
        _singleTask.Controls.Add(_source, 0, 2);
        _summary.Controls.Add(_singleTask, 0, 1);

        _currentSection = RouterSurface.Section("当前", featured: true);
        _currentSection.Margin = new Padding(0, 0, 0, 8);
        _currentSection.Controls.Add(_summary);
        _body.Controls.Add(_currentSection, 0, 1);

        // Queue and history share the first two column widths and the same source offset.
        _queue.EmptyTitle = "正在读取队列…"; _queue.EmptyDetail = "";
        _queue.Columns.AddRange(
            Column("task", "任务", 239),
            Column("priority", "优先级", 99),
            Column("source", "来源对话", 249),
            Column("wait", "等待", 65));
        _queue.Columns["priority"]!.DisplayIndex = 0;
        _queue.Columns["priority"]!.MinimumWidth = 56;
        Align(_queue.Columns["priority"]!, DataGridViewContentAlignment.MiddleLeft);
        Align(_queue.Columns["wait"]!, DataGridViewContentAlignment.MiddleRight);
        _queue.CellPainting += PaintQueuePriority;
        _queue.CellFormatting += FormatPreviewCell;
        _history.CellFormatting += FormatPreviewCell;
        _queue.Columns["source"]!.DefaultCellStyle.ForeColor = UiTokens.TextSecondary;
        _queue.Columns["wait"]!.DefaultCellStyle.ForeColor = UiTokens.Accent;
        _queue.SelectionChanged += (_, _) => { if (!_applyingQueue) UpdateControls(); };
        _top = IconButton(RouterButtonIcon.Top, "置顶", () => QueueControlAsync("move", 1));
        _up = IconButton(RouterButtonIcon.Up, "上移", () => QueueControlAsync("move", -1));
        _down = IconButton(RouterButtonIcon.Down, "下移", () => QueueControlAsync("move", 0));
        _queueCancel = IconButton(RouterButtonIcon.Close, "取消排队任务", () => QueueControlAsync("cancel", null));
        _queuePrevious = IconButton(RouterButtonIcon.Previous, "队列上一页", () => PageQueueAsync(-1));
        _queueNext = IconButton(RouterButtonIcon.Next, "队列下一页", () => PageQueueAsync(1));
        _queue.PageRequested += async (_, pages) => await PageQueueAsync(pages);
        _queuePage.Width = 64; _queuePage.TextAlign = ContentAlignment.MiddleCenter;
        var queueBody = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        queueBody.ColumnStyles.Add(new(SizeType.Percent, 100));
        queueBody.RowStyles.Add(new(SizeType.Absolute, 30));
        queueBody.RowStyles.Add(new(SizeType.Percent, 100));
        var queueActions = Flow(_queueNext, _queuePage, _queuePrevious, _queueCancel, _down, _up, _top);
        queueActions.FlowDirection = FlowDirection.RightToLeft;
        _queueEmpty.Visible = false;
        _queueEmpty.Height = 30;
        _queueEmpty.Margin = new Padding(8, 0, 0, 0);
        queueBody.Controls.Add(Header(Flow(_queueHeading, _queueEmpty), queueActions, 244), 0, 0);
        _queue.Margin = Padding.Empty;
        queueBody.Controls.Add(_queue, 0, 1);
        _queueSection = Section("排队");
        _queueSection.Margin = new Padding(0, 0, 0, 8);
        _queueSection.Controls.Add(queueBody);
        _body.Controls.Add(_queueSection, 0, 3);

        // History
        _kind.Width = _outcome.Width = 86; _day.Width = 154; _query.Width = 136;
        _kind.AccessibleName = "任务类型"; _outcome.AccessibleName = "结果"; _day.AccessibleName = "日期"; _query.AccessibleName = "搜索任务或对话";
        _historyBody = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 4 };
        _historyBody.ColumnStyles.Add(new(SizeType.Percent, 100));
        _historyBody.RowStyles.Add(new(SizeType.Absolute, 28));
        _historyBody.RowStyles.Add(new(SizeType.Absolute, 0));
        _historyBody.RowStyles.Add(new(SizeType.Absolute, 0));
        _historyBody.RowStyles.Add(new(SizeType.Percent, 100));

        _historyPrevious = IconButton(RouterButtonIcon.Previous, "历史上一页", () => PageHistoryAsync(-1));
        _historyNext = IconButton(RouterButtonIcon.Next, "历史下一页", () => PageHistoryAsync(1));
        _history.PageRequested += async (_, pages) => await PageHistoryAsync(pages);
        _filterToggle = IconButton(RouterButtonIcon.Filter, "筛选记录", async () =>
        {
            _filtersVisible = !_filtersVisible;
            _filters.Visible = _filtersVisible;
            _historyBody.RowStyles[2].Height = _filtersVisible ? 34 * _popoverScale : 0;
            ((RouterButton)_filterToggle).Selected = _filtersVisible;
            SyncHistoryMetricsLayout(performLayout: false);
            SyncBodyLayout();
            await HistoryAsync();
        });
        _historyPage.Width = 64; _historyPage.TextAlign = ContentAlignment.MiddleCenter;
        _historyToday = Button("今日", () => SelectHistoryScopeAsync(RouterHistoryRangeKind.Today));
        _historyToday.AccessibleName = "历史范围 今日";
        _historyToday.Margin = new Padding(1, 0, 1, 0);
        _historyAll = Button("全部", () => SelectHistoryScopeAsync(RouterHistoryRangeKind.All));
        _historyAll.AccessibleName = "历史范围 全部";
        _historyAll.Margin = new Padding(1, 0, 1, 0);
        SyncHistoryScopeButtons();
        _tips.SetToolTip(_historyToday, "仅查看今日已结束记录与槽位耗时拆解");
        _tips.SetToolTip(_historyAll, "查看保留窗口内全部记录与日均统计");

        _historyHeading.Dock = DockStyle.None;
        _historyHeading.AutoSize = true;
        _historyHeading.Anchor = AnchorStyles.Left;
        _historyHeading.Margin = Padding.Empty;
        _historySummary.Dock = DockStyle.Fill;
        _historySummary.Margin = Padding.Empty;
        _scopeFlow = Flow(_historyToday, _historyAll);
        _scopeFlow.Dock = DockStyle.None;
        _scopeFlow.AutoSize = true;
        _scopeFlow.Anchor = AnchorStyles.Left;
        _scopeFlow.Margin = new Padding(8, 0, 8, 0);
        var historyLeft = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 3, RowCount = 1 };
        historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        historyLeft.ColumnStyles.Add(new(SizeType.Percent, 100));
        historyLeft.RowStyles.Add(new(SizeType.Percent, 100));
        historyLeft.Controls.Add(_historyHeading, 0, 0);
        historyLeft.Controls.Add(_scopeFlow, 1, 0);
        historyLeft.Controls.Add(_historySummary, 2, 0);
        _export = IconButton(RouterButtonIcon.Export, "导出 CSV", ExportAsync);
        _historyActions = Flow(_filterToggle, _export, _historyPrevious, _historyPage, _historyNext);
        _timingSummary.TextAlign = ContentAlignment.MiddleRight;
        _timingSummary.Dock = DockStyle.Fill;
        _timingSummary.Margin = Padding.Empty;
        var right = new Panel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        right.Controls.AddRange([_historyActions, _timingSummary]);
        _historyHeader = Header(historyLeft, right, 184);
        _historyBody.Controls.Add(_historyHeader, 0, 0);
        _historyBody.Controls.Add(_historyMetrics, 0, 1);
        _historyMetrics.ZeroEditorScriptsClicked += async (_, _) => await FilterZeroEditorScriptsAsync();
        _historyMetrics.PointerTooltipChanged += (_, regionChanged) =>
        {
            if (IsDisposed || Disposing) return;
            var next = _historyMetrics.PointerTooltip;
            if (regionChanged) _tips.Hide(_historyMetrics);
            if (regionChanged || !string.Equals(_tips.GetToolTip(_historyMetrics), next, StringComparison.Ordinal))
                _tips.SetToolTip(_historyMetrics, next);
        };
        Options(_kind, [("all", "全部类型"), ("compile", "编译"), ("editmode", "EditMode"), ("playmode", "PlayMode"), ("script", "脚本")]);
        Options(_outcome, [("finished", "全部结果"), ("completed", "成功"), ("failed", "失败"), ("cancelled", "取消")]);
        Options(_day, [("all", "全部日期"), (PickDateKey, "指定日期…")]);
        _day.SelectionChangeCommitted += async (_, _) =>
        {
            if (Key(_day) == PickDateKey) await ApplyHistoryFiltersAsync();
        };
        var search = new RouterSurface { Input = true, Width = 150, Height = 30, Padding = new Padding(8, 6, 8, 6) };
        _query.Dock = DockStyle.Fill; _query.BorderStyle = BorderStyle.None; search.Controls.Add(_query);
        _filters = Flow(_kind, _outcome, _day, search, Button("筛选", () => ApplyHistoryFiltersAsync(), RouterButtonKind.Primary));
        _filters.Visible = false;
        _historyBody.Controls.Add(_filters, 0, 2);

        _history.EmptyTitle = "正在读取历史…"; _history.EmptyDetail = "";
        _history.Columns.AddRange(
            Column("createdLocal", "提交时间", 99),
            Column("task", "任务", 239),
            Column("source", "来源对话", 111),
            Column("state", "结果", 77),
            Column("executionSeconds", "占用", 61),
            Column("cleanupVerified", "释放", 65));
        Align(_history.Columns["state"]!, DataGridViewContentAlignment.MiddleCenter);
        Align(_history.Columns["executionSeconds"]!, DataGridViewContentAlignment.MiddleRight);
        Align(_history.Columns["cleanupVerified"]!, DataGridViewContentAlignment.MiddleCenter);
        _history.Columns[0].DefaultCellStyle.ForeColor = UiTokens.Muted;
        _history.Columns["source"]!.DefaultCellStyle.ForeColor = UiTokens.TextSecondary;
        _history.CellDoubleClick += (_, e) => { if (e.RowIndex >= 0) ShowRecord(_history.Rows[e.RowIndex]); };
        _history.CellPainting += PaintHistoryStatus;
        _history.Margin = Padding.Empty;
        _historyBody.Controls.Add(_history, 0, 3);
        _historySection = Section("历史");
        _historySection.Margin = Padding.Empty;
        _historySection.Controls.Add(_historyBody);
        _body.Controls.Add(_historySection, 0, 4);
    }

    private bool IsCompactMetricsViewport() =>
        _historySection.ClientSize.Height / Math.Max(1f, _popoverScale) < 205f;

    private void ApplyDensity()
    {
        _detailsToggle.Text = _details ? "收起" : "明细";
        _tips.SetToolTip(_detailsToggle, _details ? "只保留当前任务、前两项排队和最近三条记录" : "显示优先级、来源、筛选与统计");
        _scopeFlow.Visible = _filterToggle.Visible = _export.Visible = _details;
        _freshness.Visible = _details || !_available || _snapshot?.IsFresh(DateTimeOffset.UtcNow) != true;
        _filters.Visible = _details && _filtersVisible;
        _historyBody.RowStyles[2].Height = _details && _filtersVisible ? 34 * _popoverScale : 0;
        _historySummary.Visible = true;
        _historySummary.Margin = new Padding((int)Math.Round((_details ? 0 : 10) * _popoverScale), 0, 0, 0);
        _historyMetrics.SetPreview(!_details);
        _historyActions.Visible = _details;
        _timingSummary.Visible = !_details;
        _historyHeader.ColumnStyles[1].Width = (_details ? 184 : 320) * _popoverScale;
        _queue.Columns["priority"]!.Visible = _queue.Columns["source"]!.Visible = _details;
        _queue.Columns["wait"]!.DefaultCellStyle.ForeColor = _details ? UiTokens.Accent : UiTokens.Muted;
        _history.Columns["source"]!.Visible = _history.Columns["cleanupVerified"]!.Visible = _details;
        var submitted = _history.Columns["createdLocal"]!;
        submitted.DisplayIndex = _details ? 0 : 1;
        submitted.AutoSizeMode = _details ? DataGridViewAutoSizeColumnMode.Fill : DataGridViewAutoSizeColumnMode.None;
        if (!_details) submitted.Width = (int)Math.Round(82 * _popoverScale);
        Align(submitted, _details ? DataGridViewContentAlignment.MiddleLeft : DataGridViewContentAlignment.MiddleRight);
        foreach (var grid in new[] { _queue, _history })
        {
            grid.CellBorderStyle = _details ? DataGridViewCellBorderStyle.SingleHorizontal : DataGridViewCellBorderStyle.None;
            var duration = grid.Columns[grid == _queue ? "wait" : "executionSeconds"]!;
            duration.AutoSizeMode = _details ? DataGridViewAutoSizeColumnMode.Fill : DataGridViewAutoSizeColumnMode.None;
            if (!_details) duration.Width = (int)Math.Round(78 * _popoverScale);
            grid.DefaultCellStyle.Padding = new Padding((int)Math.Round((_details ? 6 : 1) * _popoverScale), 0,
                (int)Math.Round((_details ? 6 : 1) * _popoverScale), 0);
        }
        _primarySingle.RowStyles[1].Height = _details ? 20 * _popoverScale : 0;
        _primaryDetail.Visible = _details;
        _source.Visible = _details;
        _detail.Visible = _details || _headline.Accent == UiTokens.Warning || _headline.Accent == UiTokens.Negative;
        _historySection.Invalidate(true);
        _queueSection.Invalidate(true);
    }

    internal async Task SetDetailsAsync(bool enabled)
    {
        if (_controlling || _details == enabled || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        var resetQueue = !enabled && _queueOffset != 0;
        _details = enabled;
        if (!enabled)
        {
            _filtersVisible = false;
            ((RouterButton)_filterToggle).Selected = false;
            _kind.SelectedIndex = _outcome.SelectedIndex = 0;
            _query.Clear();
            _historyOffset = _queueOffset = 0;
        }
        _body.SuspendLayout();
        try
        {
            ApplyDensity();
            SyncBodyLayout();
            UpdateControls();
        }
        finally { _body.ResumeLayout(true); }
        if (_snapshot is null || !_available) return;
        var queue = !_queueReady || (!_inlineQueue && _queuePageSize != PageRows(_queue)) || resetQueue
            ? RefreshQueueAsync(userInitiated: true) : Task.CompletedTask;
        await Task.WhenAll(queue, HistoryAsync());
    }

    private void FormatPreviewCell(object? sender, DataGridViewCellFormattingEventArgs e)
    {
        if (_details || sender is not RouterGrid grid || e.RowIndex < 0 || e.ColumnIndex < 0 || e.Value is not string value) return;
        if (grid.Columns[e.ColumnIndex].Name == "createdLocal" && value.Length == 11 && value[5] == ' '
            && _historyScope != RouterHistoryRangeKind.All)
            e.Value = value[6..];
        else if (grid.Columns[e.ColumnIndex].Name == "wait" && value.Length > 0 && value != "—")
            e.Value = "已等 " + value;
        else if (grid.Columns[e.ColumnIndex].Name == "task" && value.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase))
            e.Value = "验证 " + value[11..];
    }

    // Use the same controls, anchors and column order for a glance and for in-place detail.
    private void SyncBodyLayout()
    {
        if (_layingOutBody || IsDisposed || Disposing || _historySection is null || _historySection.IsDisposed) return;
        _layingOutBody = true;
        _body.SuspendLayout();
        try
        {
            var s = Math.Max(1f, _popoverScale);
            var height = Math.Max(1f, _body.ClientSize.Height / s);
            var filtered = _project != RouterMonitorClient.AllProjects;
            var single = filtered && !_sharedWorkspace;
            var disconnected = !_available && _viewFailureNotice.Length > 0;
            var pool = !single && !disconnected && _verifyBoard.Model.Available;
            var empty = _queueReady && _queueTotal == 0 && _snapshot?.QueuedCount == 0;
            var primary = single ? 0f : _primaryLogicalHeight;
            if (primary > 120) primary = Math.Min(primary, height >= 455 ? 162 : 105);
            else if (_details && primary is 78 or 98) primary += 20;
            var urgent = _headline.Accent == UiTokens.Warning || _headline.Accent == UiTokens.Negative;
            var current = !single || disconnected ? 0f : _details ? 104f : urgent ? 98f : 78f;
            var verify = pool ? _verifyBoard.DesiredLogicalHeight + 24f : 0;
            var available = Math.Max(0, height - primary - current - verify);
            var queue = empty ? 54f : !_details || available < 270 ? 108f : Math.Clamp(available * .46f, 136f, 270f);
            var historyMin = _filtersVisible ? 132 : _details ? 110 : 162;
            if (available - queue < historyMin) queue = Math.Max(empty ? 54f : 84f, available - historyMin);
            if (disconnected) queue = 0;
            var history = available - queue;
            _history.ColumnHeadersVisible = _details && history >= 138;
            _historyHeading.Text = _details ? "历史" : _historyScope switch
            {
                RouterHistoryRangeKind.Today => "今日记录",
                RouterHistoryRangeKind.Day => _customHistoryDay,
                _ => "最近记录",
            };
            _primarySection.Visible = !single;
            _currentSection.Visible = single && !disconnected;
            _scopeButton.Visible = filtered;
            _verifySection.Visible = pool;
            _queueSection.Visible = _historySection.Visible = !disconnected;
            _inlineQueue = empty;
            _queueEmpty.Visible = empty;
            _queue.Visible = !empty;
            _queue.ColumnHeadersVisible = _details && queue >= 110;
            _detail.Visible = _details || urgent;
            SetHeight(0, primary);
            SetHeight(1, current);
            SetHeight(2, verify);
            SetHeight(3, queue);

            void SetHeight(int row, float logical)
            {
                var target = (float)Math.Round(logical * s);
                if (Math.Abs(_body.RowStyles[row].Height - target) >= .5f) _body.RowStyles[row].Height = target;
            }
        }
        finally
        {
            _body.ResumeLayout(true);
            _layingOutBody = false;
        }
        SyncHistoryMetricsLayout(false);
    }

    private void PaintQueuePriority(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex < 0 || e.ColumnIndex != _queue.Columns["priority"]!.Index) return;
        var tone = _queue.Rows[e.RowIndex].Cells[e.ColumnIndex].Tag as string;
        _queue.PaintPill(e, tone switch
        {
            "high" => UiTokens.Warning,
            "low" => UiTokens.Muted,
            "missing" => UiTokens.Disabled,
            "unknown" => UiTokens.TextSecondary,
            _ => UiTokens.Accent,
        });
    }

    private void PaintHistoryStatus(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.Graphics is not { } graphics || e.RowIndex < 0 || e.ColumnIndex < 0 || _history.Rows[e.RowIndex].Tag is not JsonElement row) return;
        var column = _history.Columns[e.ColumnIndex].Name;
        if (column is not ("state" or "cleanupVerified")) return;
        if (column == "state")
        {
            var status = RouterVisualPalette.State(RouterJson.Text(row, "outcome"));
            if (_details) _history.PaintPill(e, status);
            else
            {
                e.Paint(e.ClipBounds, DataGridViewPaintParts.Background | DataGridViewPaintParts.SelectionBackground);
                var label = e.FormattedValue?.ToString() ?? "";
                if (!RouterJson.Boolean(row, "cleanupVerified")) { label += " · 待确认"; if (status == UiTokens.Positive) status = UiTokens.Warning; }
                TextRenderer.DrawText(graphics, label, _history.Font, e.CellBounds, status == UiTokens.Positive ? UiTokens.TextSecondary : status,
                    TextFormatFlags.SingleLine | TextFormatFlags.Right | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.EndEllipsis);
                e.Handled = true;
            }
            return;
        }
        e.Paint(e.ClipBounds, DataGridViewPaintParts.Background | DataGridViewPaintParts.SelectionBackground | DataGridViewPaintParts.Border);
        var color = RouterJson.Boolean(row, "cleanupVerified") ? UiTokens.Positive : UiTokens.Warning;
        TextRenderer.DrawText(graphics, e.FormattedValue?.ToString() ?? "", _history.Font, e.CellBounds, color,
            TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
        e.Handled = true;
    }

    private void ApplyDetailsCurrentTask(RouterSnapshot snapshot, bool fresh)
    {
        var all = snapshot.ProjectKey == RouterMonitorClient.AllProjects;
        _currentMenuButton.Visible = _details && !all && _pinned;

        var hasWindow = RouterMonitorClient.HasActiveEditorWindow(snapshot.View);
        var active = RouterJson.IsHex(RouterJson.Text(snapshot.View, "requestId"), 32) || hasWindow;
        var taskHeading = RouterTaskPresentation.Heading(RouterJson.Text(snapshot.View, "task"));
        _task.Text = active ? taskHeading.Title : "";
        SetTip(_task, taskHeading.Original); _task.AccessibleDescription = taskHeading.Original;
        var owner = RouterJson.Text(RouterJson.Field(snapshot.View, "owner"), "label");
        _metrics.Text = active ? ElapsedText(snapshot.View, fresh) : "";
        _source.Text = string.IsNullOrWhiteSpace(owner) ? "" : "来源   " + RouterTaskPresentation.Source(owner);
        SetTip(_source, owner); _source.AccessibleDescription = owner;
        var observation = Observation(snapshot.View);
        var progress = fresh ? RouterJson.Text(snapshot.View, "progressClock") : "";
        var detailText = string.Join("  ·  ", new[] { progress, observation.Length == 0 ? taskHeading.Context : observation }
            .Where(text => !string.IsNullOrWhiteSpace(text)));
        if (!_details && observation.Length > 0) detailText = observation;
        _detail.Text = !active && string.IsNullOrWhiteSpace(detailText)
            ? (fresh ? "当前无运行中任务" : "")
            : detailText;
        SetTip(_detail, JoinDetails(taskHeading.Context, progress, observation));
        SetTip(_headline, observation);
        SetTip(_metrics, progress);
    }

    private void SyncProjectTitle(RouterSnapshot snapshot)
    {
        if (_project == RouterMonitorClient.AllProjects) { _scopeButton.Text = ""; return; }
        var name = snapshot.Projects.ValueKind == JsonValueKind.Array
            ? RouterJson.Text(snapshot.Projects.EnumerateArray().FirstOrDefault(p => RouterJson.Text(p, "key") == _project), "name")
            : "";
        var caption = name.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase)
            ? $"验证 {RouterVerifyOverviewModel.ShortSlotName(name)}"
            : name.Length == 0 ? "当前项目" : RouterTaskPresentation.ProjectCaption(name);
        _scopeButton.Text = $"只看 {(caption.Length > 10 ? caption[..9] + "…" : caption)}  ×";
        SetTip(_scopeButton, $"正在筛选 {name} 的队列和历史，点击清除");
    }

    private Task ShowProjectsAsync()
    {
        if (!_pinned) RequestPinChange(true);
        BuildProjectMenu();
        _projectsMenu.Show(_more, new Point(0, _more.Height));
        return Task.CompletedTask;
    }

    internal ContextMenuStrip BuildProjectMenu()
    {
        foreach (var previous in _projectsMenu.Items.Cast<ToolStripItem>().ToArray()) previous.Dispose();
        if (_snapshot is { Projects.ValueKind: JsonValueKind.Array } snapshot)
        {
            foreach (var row in OrderedProjects(snapshot.Projects))
            {
                var key = RouterJson.Text(row, "key");
                var name = RouterJson.Text(row, "name");
                if (!RouterJson.IsHex(key, 64) || name.Length == 0) continue;
                var caption = name.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase)
                    ? $"验证 {RouterVerifyOverviewModel.ShortSlotName(name)}" : name;
                var item = MenuItem(caption.Replace("&", "&&", StringComparison.Ordinal), () => ToggleProjectAsync(key));
                item.Checked = key == _project;
                item.Tag = key;
                _projectsMenu.Items.Add(item);
            }
        }
        if (_projectsMenu.Items.Count == 0) _projectsMenu.Items.Add(new ToolStripMenuItem("暂无可用项目") { Enabled = false });
        return _projectsMenu;
    }

    private void SyncHistoryScopeButtons()
    {
        _historyToday.Selected = _historyScope == RouterHistoryRangeKind.Today;
        _historyAll.Selected = _historyScope == RouterHistoryRangeKind.All;
    }

    private string EffectiveHistoryDay(DateOnly today) => _historyScope switch
    {
        RouterHistoryRangeKind.Today => today.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture),
        RouterHistoryRangeKind.Day when !string.IsNullOrWhiteSpace(_customHistoryDay) => _customHistoryDay,
        _ => "all",
    };

    internal void SetHistoryScopePreference(string? scopeName)
    {
        var normalized = UsagePopoverPreferences.NormalizeRouterHistoryScope(scopeName);
        var next = normalized == UsagePopoverPreferences.RouterScopeAll
            ? RouterHistoryRangeKind.All
            : RouterHistoryRangeKind.Today;
        if (_historyScope == next && _customHistoryDay == "all") return;
        _historyScope = next;
        _customHistoryDay = "all";
        _historyOffset = 0;
        SyncHistoryScopeButtons();
        if (Visible && _snapshot is not null && !IsDisposed) _ = HistoryAsync();
    }

    private async Task SelectHistoryScopeAsync(RouterHistoryRangeKind scope)
    {
        if (_controlling || _historyScope == scope) return;
        if (!_pinned) RequestPinChange(true);
        _historyScope = scope;
        _customHistoryDay = "all";
        _historyOffset = 0;
        SyncHistoryScopeButtons();
        if (scope is RouterHistoryRangeKind.Today or RouterHistoryRangeKind.All)
        {
            HistoryScopeChanged?.Invoke(this, scope == RouterHistoryRangeKind.All
                ? UsagePopoverPreferences.RouterScopeAll
                : UsagePopoverPreferences.RouterScopeToday);
        }
        await HistoryAsync();
    }

    private async Task FilterZeroEditorScriptsAsync()
    {
        if (_controlling || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        if (!_filtersVisible)
        {
            _filtersVisible = true;
            _filters.Visible = true;
            _historyBody.RowStyles[2].Height = 34 * _popoverScale;
            ((RouterButton)_filterToggle).Selected = true;
            SyncHistoryMetricsLayout(performLayout: false);
            SyncBodyLayout();
        }
        var exact = _historyMetrics.Data.SlotDetails?.CanFilterWithoutCli == true;
        var filter = exact ? "script_no_cli" : "script";
        var scriptChoice = _kind.Items.Cast<Choice>().FirstOrDefault(c => c.Key == filter);
        if (exact && scriptChoice is null)
        {
            scriptChoice = new(filter, "未见 CLI");
            _kind.Items.Add(scriptChoice);
        }
        if (scriptChoice is not null) _kind.SelectedItem = scriptChoice;
        _historyOffset = 0;
        await HistoryAsync();
    }

    internal async Task ApplyHistoryFiltersAsync(Func<DateOnly, DateOnly?>? pickDate = null)
    {
        if (_controlling || _modal || IsDisposed) return;
        var today = DateOnly.FromDateTime(DateTime.Now);
        var pickedDay = Key(_day);
        if (pickedDay == PickDateKey)
        {
            var effectiveDay = EffectiveHistoryDay(today);
            var initial = DateOnly.TryParseExact(effectiveDay, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var current)
                ? current : today;
            var date = (pickDate ?? ChooseHistoryDate)(initial);
            if (date is null)
            {
                _day.SelectedItem = _day.Items.Cast<Choice>().FirstOrDefault(choice => choice.Key == effectiveDay) ?? _day.Items[0];
                return;
            }
            pickedDay = HistoryDateKey(date.Value);
        }
        var todayKey = HistoryDateKey(today);
        string? persistedScope = null;
        if (pickedDay == "all")
        {
            _historyScope = RouterHistoryRangeKind.All;
            _customHistoryDay = "all";
            persistedScope = UsagePopoverPreferences.RouterScopeAll;
        }
        else if (pickedDay == todayKey)
        {
            _historyScope = RouterHistoryRangeKind.Today;
            _customHistoryDay = "all";
            persistedScope = UsagePopoverPreferences.RouterScopeToday;
        }
        else
        {
            _historyScope = RouterHistoryRangeKind.Day;
            _customHistoryDay = pickedDay;
        }
        _historyOffset = 0;
        SyncHistoryScopeButtons();
        if (persistedScope is not null) HistoryScopeChanged?.Invoke(this, persistedScope);
        await HistoryAsync();
    }

    private static string HistoryDateKey(DateOnly date) => date.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);

    private DateOnly? ChooseHistoryDate(DateOnly initial)
    {
        _day.DroppedDown = false;
        _modal = true;
        try
        {
            using var dialog = new Form
            {
                Text = "选择历史日期", Font = SystemFonts.MessageBoxFont, BackColor = UiTokens.CardSurface,
                ForeColor = UiTokens.Text, FormBorderStyle = FormBorderStyle.FixedDialog, StartPosition = FormStartPosition.CenterParent,
                ShowInTaskbar = false, ShowIcon = false, MinimizeBox = false, MaximizeBox = false,
                AutoScaleDimensions = new SizeF(96, 96), AutoScaleMode = AutoScaleMode.Dpi,
                ClientSize = new Size(238, 86), Padding = new Padding(12),
            };
            var picker = new DateTimePicker
            {
                AccessibleName = "查询日期", Format = DateTimePickerFormat.Custom, CustomFormat = "yyyy-MM-dd",
                Value = initial.ToDateTime(TimeOnly.MinValue), Dock = DockStyle.Top,
            };
            var confirm = new RouterButton { Text = "查询", DialogResult = DialogResult.OK, Kind = RouterButtonKind.Primary };
            var cancel = new RouterButton { Text = "取消", DialogResult = DialogResult.Cancel };
            var footer = Flow(confirm, cancel);
            footer.Dock = DockStyle.Bottom;
            footer.Height = 32;
            dialog.Controls.AddRange([footer, picker]);
            dialog.AcceptButton = confirm;
            dialog.CancelButton = cancel;
            return dialog.ShowDialog(this) == DialogResult.OK ? DateOnly.FromDateTime(picker.Value) : null;
        }
        finally { _modal = false; }
    }

    private void ClearHistoryMetrics()
    {
        _metricsLogicalHeight = 0;
        _committedHistoryMetrics = null;
        _committedHistoryMetricsTooltip = "";
        _historyMetrics.Visible = false;
        _historyMetrics.Update(new(0, 0, 0, null, "", ""), false, "");
        _timingSummary.Text = "";
        _historyBody.RowStyles[1].Height = 0;
    }

    private int EffectiveMetricsLogicalHeight() =>
        (_filtersVisible && IsCompactMetricsViewport()) || _historySection.Height < (_details ? 106 : 112) * _popoverScale
            ? 0 : _historyMetrics.DesiredLogicalHeight;

    private void SyncHistoryMetricsLayout(bool performLayout = true)
    {
        var targetMetricsLogical = EffectiveMetricsLogicalHeight();
        _metricsLogicalHeight = targetMetricsLogical;
        _historyMetrics.Visible = targetMetricsLogical > 0;
        var targetMetricsHeight = targetMetricsLogical * _popoverScale;
        if (Math.Abs(_historyBody.RowStyles[1].Height - targetMetricsHeight) >= 0.5f)
        {
            _historyBody.RowStyles[1].Height = targetMetricsHeight;
            if (performLayout) _historyBody.PerformLayout();
        }
    }

    private void ApplyHistoryMetrics(RouterDailyThroughput throughput, string tooltip)
    {
        _historyMetrics.Update(throughput, IsCompactMetricsViewport(), tooltip);
        _timingSummary.Text = _historyMetrics.TimingSummary;
        SetTip(_timingSummary, tooltip);
        SyncHistoryMetricsLayout();
    }

    private void PopulateHistoryRows(IReadOnlyList<JsonElement> items, string selectedHistory)
    {
        _history.SuspendLayout();
        try
        {
            for (var i = 0; i < items.Count; i++)
            {
                var rowData = items[i];
                var id = RouterJson.Text(rowData, "id");
                if (i >= _history.RowCount)
                {
                    var rawSource = RouterJson.Text(rowData, "source", RouterJson.Text(rowData, "threadId"));
                    var n = _history.Rows.Add(
                        SubmittedTime(RouterJson.HistoryCreatedLocal(rowData)),
                        RouterJson.HistoryTask(rowData),
                        RouterTaskPresentation.Source(rawSource),
                        ResultName(rowData),
                        RouterTaskPresentation.FormatCellDuration(RouterJson.Number(rowData, "occupiedSeconds") ?? RouterJson.Number(rowData, "executionSeconds")),
                        RouterJson.Boolean(rowData, "cleanupVerified") ? "✓" : "待确认");
                    var added = _history.Rows[n];
                    added.Tag = rowData;
                    added.Cells["task"]!.ToolTipText = JoinDetails(RouterJson.HistoryTask(rowData), rawSource);
                    added.Cells[0].ToolTipText = RouterJson.HistoryCreatedLocal(rowData);
                    added.Cells[2].ToolTipText = rawSource;
                    added.Cells[4].ToolTipText = TimingDetails(rowData, includeSectionHeaders: false);
                    added.Selected = selectedHistory.Length > 0 && id == selectedHistory;
                    continue;
                }

                var existing = _history.Rows[i];
                var nextSource = RouterJson.Text(rowData, "source", RouterJson.Text(rowData, "threadId"));
                var unchanged = existing.Tag is JsonElement prev
                    && RouterJson.Text(prev, "id") == id
                    && RouterJson.Text(prev, "outcome") == RouterJson.Text(rowData, "outcome")
                    && RouterJson.Text(prev, "failureClass") == RouterJson.Text(rowData, "failureClass")
                    && RouterJson.Boolean(prev, "cleanupVerified") == RouterJson.Boolean(rowData, "cleanupVerified")
                    && RouterJson.Number(prev, "occupiedSeconds") == RouterJson.Number(rowData, "occupiedSeconds")
                    && RouterJson.Number(prev, "executionSeconds") == RouterJson.Number(rowData, "executionSeconds")
                    && RouterJson.HistoryCreatedLocal(prev) == RouterJson.HistoryCreatedLocal(rowData)
                    && RouterJson.HistoryTask(prev) == RouterJson.HistoryTask(rowData)
                    && RouterJson.Text(prev, "source", RouterJson.Text(prev, "threadId")) == nextSource;
                existing.Tag = rowData;
                if (!unchanged)
                {
                    existing.SetValues(
                        SubmittedTime(RouterJson.HistoryCreatedLocal(rowData)),
                        RouterJson.HistoryTask(rowData),
                        RouterTaskPresentation.Source(nextSource),
                        ResultName(rowData),
                        RouterTaskPresentation.FormatCellDuration(RouterJson.Number(rowData, "occupiedSeconds") ?? RouterJson.Number(rowData, "executionSeconds")),
                        RouterJson.Boolean(rowData, "cleanupVerified") ? "✓" : "待确认");
                    existing.Cells["task"]!.ToolTipText = JoinDetails(RouterJson.HistoryTask(rowData), nextSource);
                    existing.Cells[0].ToolTipText = RouterJson.HistoryCreatedLocal(rowData);
                    existing.Cells[2].ToolTipText = nextSource;
                    existing.Cells[4].ToolTipText = TimingDetails(rowData, includeSectionHeaders: false);
                }
                existing.Selected = selectedHistory.Length > 0 && id == selectedHistory;
            }
            while (_history.RowCount > items.Count) _history.Rows.RemoveAt(_history.RowCount - 1);
            if (selectedHistory.Length == 0) { _history.ClearSelection(); _history.CurrentCell = null; }
        }
        finally { _history.ResumeLayout(); }
    }

    private async Task ExportAsync()
    {
        if (_snapshot is null) return;
        if (_snapshot.ProjectKey == RouterMonitorClient.AllProjects) { _notice.Text = "请选择单个项目后导出原始 CSV。"; return; }
        using var save = new SaveFileDialog { Filter = "CSV|*.csv", FileName = "router-history-" + DateTime.Now.ToString("yyyyMMdd") + ".csv" };
        _modal = true;
        try { if (save.ShowDialog(this) != DialogResult.OK) return; }
        finally { _modal = false; }
        try { await File.WriteAllTextAsync(save.FileName, await _client.ExportAsync(_snapshot.ProjectKey, _stop.Token), new UTF8Encoding(true), _stop.Token); _notice.Text = save.FileName; }
        catch (Exception e) when (Expected(e))
        {
            if (!IsDisposed && !_stop.IsCancellationRequested)
            {
                RecordReadFailure("export", _snapshot.ProjectKey, e);
                _notice.Text = "CSV 导出失败";
            }
        }
    }

    private void ShowRecord(DataGridViewRow row)
    {
        if (row.Tag is not JsonElement value) return;
        _modal = true;
        try
        {
            using var dialog = CreateRecordDialog(value);
            dialog.ShowDialog(this);
        }
        finally { _modal = false; }
    }

    internal static MonitorRecordDialog CreateRecordDialog(JsonElement row)
    {
        var task = RouterJson.HistoryTask(row);
        var submitted = SubmittedTime(RouterJson.HistoryCreatedLocal(row));
        var released = RouterJson.Boolean(row, "cleanupVerified") ? "已确认" : "待确认";
        var rawSource = RouterJson.Text(row, "source", RouterJson.Text(row, "threadId"));
        var source = rawSource.Length > 0 ? RouterTaskPresentation.Source(rawSource) : "";
        var provenance = FormatSourceProvenance(row);
        var basic = JoinDetails(
            "── 基本信息",
            $"结果  {ResultName(row)}",
            $"提交  {submitted}",
            $"资源释放  {released}",
            source.Length > 0 ? "来源  " + source : "",
            provenance.Length > 0 ? "来源标识  " + provenance : "");
        var summary = basic + Environment.NewLine + Environment.NewLine + TimingDetails(row, includeSectionHeaders: true);
        return new("任务记录", task.Length > 0 ? task : "任务记录", summary, row.GetRawText());
    }

    private static string FormatSourceProvenance(JsonElement row)
    {
        var identity = RouterJson.Field(row, "sourceIdentity");
        var owner = RouterJson.Field(row, "owner");
        var agent = RouterJson.Text(identity, "agent", RouterJson.Text(owner, "agent"));
        var instance = RouterJson.Text(owner, "instanceLabel", RouterJson.Text(identity, "instanceId"));
        var session = RouterJson.Text(identity, "sessionId", RouterJson.Text(owner, "sessionId"));
        var thread = RouterJson.Text(row, "threadId", RouterJson.Text(owner, "threadId"));
        var parts = new List<string>(3);
        if (agent.Length > 0) parts.Add(instance.Length > 0 && !instance.Equals(agent, StringComparison.OrdinalIgnoreCase) ? $"{agent} ({instance})" : agent);
        else if (instance.Length > 0) parts.Add(instance);
        if (session.Length > 0) parts.Add(session);
        if (thread.Length > 0 && !thread.Equals(session, StringComparison.OrdinalIgnoreCase)) parts.Add("thread " + thread);
        return string.Join(" · ", parts);
    }

    private static string ResultName(JsonElement row) => RouterJson.Text(row, "failureClass") switch
    {
        "dispatch_preflight_failed" => "派发前拒绝",
        "input_changed_before_dispatch" => "输入变化 · 未执行",
        "compile_failed" => "编译失败",
        "validation_failed" => "测试失败",
        "queue_timeout" => "排队超时",
        "execution_timeout" => "执行超时",
        "cleanup_unconfirmed" => "清理待确认",
        _ => RouterJson.Text(row, "outcome") switch { "completed" => "成功", "failed" => "失败", "cancelled" => "取消", _ => "未结束" },
    };

    private static string FormatGroupStats(JsonElement group)
    {
        var category = RouterJson.Text(group, "category");
        var occP95 = RouterJson.Number(group, "occupiedSecondsP95") is { } op ? $"{op:0.##}s" : Seconds(group, "executionSecondsP95");
        var p95 = $"P95 排队/占用/清理 {Seconds(group, "queueSecondsP95")}/{occP95}/{Seconds(group, "cleanupSecondsP95")}";
        if (RouterJson.Number(group, "occupiedSecondsMean") is not { } occMean)
            return $"{category} {p95}";
        var edMean = RouterJson.Number(group, "editorActiveSecondsMean") is { } ed ? RouterTaskPresentation.FormatDuration(ed) : "—";
        var (cleanup, other) = RouterTaskPresentation.SplitOverhead(
            RouterJson.Number(group, "routerOverheadSecondsMean") ?? 0d, RouterJson.Number(group, "cleanupSecondsMean") ?? 0d);
        var neMean = RouterJson.Number(group, "nonEditorScriptSecondsMean") is { } ne ? RouterTaskPresentation.FormatDuration(ne) : "—";
        return $"{category} 均占 {RouterTaskPresentation.FormatDuration(occMean)}（Editor {edMean} / 清理 {RouterTaskPresentation.FormatDuration(cleanup)} / 准备与等待 {RouterTaskPresentation.FormatDuration(other)} / 脚本其他 {neMean}） · {p95}";
    }

    private static string TimingDetails(JsonElement row, bool includeSectionHeaders = false)
    {
        var lines = new List<string>();
        if (includeSectionHeaders) lines.Add("── 阶段耗时");
        lines.Add($"排队 {Seconds(row, "queueSeconds")}");
        lines.Add($"资源占用 {Seconds(row, "executionSeconds")}");
        if (RouterJson.Text(row, "failureClass") == "dispatch_preflight_failed") lines.Add("原生操作未执行");
        foreach (var (field, label) in new[] { ("preflightSeconds", "派发前检查"), ("dispatchRecoveryWaitSeconds", "派发恢复等待"),
                     ("nativeTestSeconds", "原生测试"), ("recoverySeconds", "恢复执行"), ("recoveryWaitSeconds", "恢复等待") })
            if (RouterJson.Number(row, field) is not null) lines.Add(label + " " + Seconds(row, field));
        lines.Add("清理 " + Seconds(row, "cleanupSeconds"));
        var admission = RouterJson.Field(row, "admissionDiagnostics");
        if (RouterJson.Text(admission, "lastReadbackState") == "ready"
            && RouterJson.Number(admission, "readyToDispatchSeconds") is double delay && delay >= 0)
            lines.Add("就绪到派发 " + RouterTaskPresentation.DispatchLatency(delay));
        if (RouterJson.Number(row, "occupiedSeconds") is { } occ)
        {
            if (includeSectionHeaders)
            {
                lines.Add("");
                lines.Add("── 槽位时间拆解");
            }
            lines.Add("槽位总占用 " + RouterTaskPresentation.FormatDuration(occ));
            var edVal = RouterJson.Number(row, "editorActiveSeconds");
            var edText = edVal is { } ed ? RouterTaskPresentation.FormatDuration(ed) : "未观测";
            var (cleanup, other) = RouterTaskPresentation.SplitOverhead(
                RouterJson.Number(row, "routerOverheadSeconds") ?? 0d, RouterJson.Number(row, "cleanupSeconds") ?? 0d);
            var neText = RouterJson.Number(row, "nonEditorScriptSeconds") is { } ne ? RouterTaskPresentation.FormatDuration(ne) : "—";
            var unSuffix = RouterJson.Number(row, "unmeasuredSeconds") is { } un && un > 0.05
                ? $" · 未拆分 {RouterTaskPresentation.FormatDuration(un)}"
                : "";
            lines.Add($"时间拆分  Editor 计时 {edText} · 清理确认 {RouterTaskPresentation.FormatDuration(cleanup)} · 准备与等待 {RouterTaskPresentation.FormatDuration(other)} · 脚本其他耗时 {neText}{unSuffix}");
            var cliCount = row.ValueKind == JsonValueKind.Object && row.TryGetProperty("editorCliCallCount", out var cliEl) && cliEl.ValueKind == JsonValueKind.Number
                ? cliEl.GetInt32()
                : (int?)null;
            if (cliCount is { } count)
            {
                var cliSec = RouterJson.Number(row, "editorCliSeconds") is { } cs ? RouterTaskPresentation.FormatDuration(cs) : "0s";
                lines.Add(string.Create(CultureInfo.InvariantCulture, $"Unity CLI 调用 {count:N0} 次（{cliSec}）"));
            }
            if (RouterJson.Text(row, "kind") == "script" && cliCount == 0 && edVal is 0)
                lines.Add("本次未观测到 Unity CLI 进程");
        }
        return string.Join(Environment.NewLine, lines);
    }

    private static string Seconds(JsonElement row, string name) => RouterJson.Number(row, name) is { } n ? $"{n:0.##}s" : "—";
    private static string SubmittedTime(string value) => DateTimeOffset.TryParse(value, CultureInfo.InvariantCulture, DateTimeStyles.None, out var time)
        ? time.ToString("MM-dd HH:mm", CultureInfo.InvariantCulture) : value;
}
