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
    private readonly record struct BodyLayout(Size Size, float Scale, bool Filtered, bool Disconnected,
        int Primary, int Pool, bool Empty, bool Urgent, bool Details, bool Filters, RouterHistoryRangeKind Scope, string Day);
    private BodyLayout? _lastBodyLayout;
    private FlowLayoutPanel _queueActions = null!;
    private TableLayoutPanel _historyLeft = null!;
    private readonly Label _queueEmpty = Label("暂无排队任务", 156);
    // The shared workspace already owns a task card. Only direct project
    // windows need this second layout and its native child handles.
    private sealed record DirectTask(RouterSurface Section, RouterStatusBadge Headline,
        Label Title, Label Time, Label Detail, Label Source);
    private DirectTask? _direct;
    private readonly Label _queuePage = MonitorTablePager.PageLabel(72);
    private readonly Label _historyPage = MonitorTablePager.PageLabel(72);
    private readonly RouterGrid _queue = Grid();
    private readonly RouterGrid _history = Grid();
    private readonly ComboBox _kind = Combo(110), _outcome = Combo(110), _day = Combo(135);
    private readonly TextBox _query = new() { Width = 190, MaxLength = 160, PlaceholderText = "搜索任务或对话" };
    private ToolStripMenuItem _cancel = null!, _release = null!, _nativeStop = null!;
    private Button _queueCancel = null!, _top = null!, _up = null!, _down = null!, _currentMenuButton = null!, _filterToggle = null!, _export = null!, _queuePrevious = null!, _queueNext = null!, _historyPrevious = null!, _historyNext = null!;
    private RouterButton _historyToday = null!, _historyAll = null!;
    private readonly ContextMenuStrip _currentMenu = new() { ShowImageMargin = false };
    private FlowLayoutPanel _filters = null!;
    private readonly Label _queueHeading = Label("排队", 165), _historyHeading = Label("历史", 40), _historySummary = Label("", 260);
    private readonly Panel _historyTools = new UiPanel() { Dock = DockStyle.Fill, Margin = Padding.Empty };
    private readonly RouterHistoryMetricsStrip _historyMetrics = new() { Dock = DockStyle.Fill, Visible = false };
    private TableLayoutPanel _historyBody = null!;

    private DirectTask BuildDirectTask()
    {
        var heading = Label("当前", 52);
        var headline = new RouterStatusBadge { Text = "读取中", Margin = Padding.Empty };
        var title = Label("", 760);
        var time = Label("", 420);
        var detail = Label("", 760);
        var source = Label("", 760);
        heading.Height = 25;
        heading.Margin = Padding.Empty;
        time.TextAlign = ContentAlignment.MiddleRight;
        title.Dock = time.Dock = detail.Dock = source.Dock = DockStyle.Fill;
        title.Margin = time.Margin = detail.Margin = source.Margin = Padding.Empty;
        SetLogicalFont(heading, "Segoe UI", UiTokens.FontBody, FontStyle.Bold);
        SetLogicalFont(headline, Font.FontFamily.Name, 10.5f, FontStyle.Bold);
        SetLogicalFont(title, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(time, Font.FontFamily.Name, 12, FontStyle.Bold);
        SetLogicalFont(detail, Font.FontFamily.Name, 10.5f);
        SetLogicalFont(source, Font.FontFamily.Name, 10.5f);

        var actions = Flow(_currentMenuButton);
        actions.FlowDirection = FlowDirection.RightToLeft;
        var layout = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 4 };
        layout.ColumnStyles.Add(new(SizeType.Percent, 100));
        foreach (var height in new[] { 26, 22, 18 }) layout.RowStyles.Add(new(SizeType.Absolute, height));
        layout.RowStyles.Add(new(SizeType.Percent, 100));
        layout.Controls.Add(Header(Flow(heading, headline), actions, 120), 0, 0);
        layout.Controls.Add(Header(title, time, 138), 0, 1);
        layout.Controls.Add(detail, 0, 2);
        layout.Controls.Add(source, 0, 3);
        var section = RouterSurface.Section("当前", featured: true);
        section.Margin = new Padding(0, 0, 0, 8);
        section.Controls.Add(layout);
        _body.Controls.Add(section, 0, 1);
        return new(section, headline, title, time, detail, source);
    }

    private void BuildTables()
    {
        _queueHeading.Height = 30;
        _historyHeading.Height = _historySummary.Height = 28;
        _queueHeading.Margin = _historyHeading.Margin = _historySummary.Margin = _notice.Margin = Padding.Empty;
        _notice.Dock = DockStyle.Fill;
        _currentMenuButton = IconButton(RouterButtonIcon.More, "当前任务操作", () =>
        {
            if (!Switching) _currentMenu.Show(_currentMenuButton, new Point(0, _currentMenuButton.Height));
            return Task.CompletedTask;
        });
        _currentMenuButton.Visible = _project != RouterMonitorClient.AllProjects;
        _nativeStop = MenuItem("停止并收尾", () => CurrentControlAsync("stop"));
        _cancel = MenuItem("请求取消", () => CurrentControlAsync("cancel"));
        _release = MenuItem("复检清理", () => CurrentControlAsync("release"));
        _currentMenu.Items.AddRange([_nativeStop, _cancel, _release]);

        if (!_sharedWorkspace) _direct = BuildDirectTask();

        // Queue and history share the first two column widths and the same source offset.
        _queue.EmptyTitle = "正在读取队列…"; _queue.EmptyDetail = "";
        _queue.Columns.AddRange(
            Column("task", "任务", 270),
            Column("priority", "优先级", 96),
            Column("source", "来源", 212),
            Column("wait", "等待", 74));
        _queue.Columns["priority"]!.DisplayIndex = 0;
        _queue.Columns["priority"]!.MinimumWidth = 56;
        Align(_queue.Columns["priority"]!, DataGridViewContentAlignment.MiddleCenter);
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
        var queueBody = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        queueBody.ColumnStyles.Add(new(SizeType.Percent, 100));
        queueBody.RowStyles.Add(new(SizeType.Absolute, 30));
        queueBody.RowStyles.Add(new(SizeType.Percent, 100));
        _queueActions = Flow(_queueNext, _queuePage, _queuePrevious, _queueCancel, _down, _up, _top);
        _queueActions.FlowDirection = FlowDirection.RightToLeft;
        _queueEmpty.Visible = false;
        _queueEmpty.Height = 30;
        _queueEmpty.Margin = new Padding(8, 0, 0, 0);
        queueBody.Controls.Add(Header(Flow(_queueHeading, _queueEmpty), _queueActions, 264), 0, 0);
        _queue.Margin = Padding.Empty;
        queueBody.Controls.Add(_queue, 0, 1);
        _queueSection = Section("排队");
        _queueSection.Margin = new Padding(0, 0, 0, 8);
        _queueSection.Controls.Add(queueBody);
        _body.Controls.Add(_queueSection, 0, 3);

        // History
        _kind.Width = _outcome.Width = 94; _day.Width = 128;
        _kind.AccessibleName = "任务类型"; _outcome.AccessibleName = "结果"; _day.AccessibleName = "日期"; _query.AccessibleName = "搜索任务或对话";
        _historyBody = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 3 };
        _historyBody.ColumnStyles.Add(new(SizeType.Percent, 100));
        _historyBody.RowStyles.Add(new(SizeType.Absolute, 28));
        _historyBody.RowStyles.Add(new(SizeType.Absolute, 0));
        _historyBody.RowStyles.Add(new(SizeType.Percent, 100));

        _historyPrevious = IconButton(RouterButtonIcon.Previous, "历史上一页", () => PageHistoryAsync(-1));
        _historyNext = IconButton(RouterButtonIcon.Next, "历史下一页", () => PageHistoryAsync(1));
        _history.PageRequested += async (_, pages) => await PageHistoryAsync(pages);
        _filterToggle = IconButton(RouterButtonIcon.Filter, "筛选记录", async () =>
        {
            if (Switching || _controlling) return;
            SetFiltersVisible(!_filtersVisible);
            if (!TryShowCachedPage()) await HistoryAsync();
        });
        _historyToday = Button("今日", () => SelectHistoryScopeAsync(RouterHistoryRangeKind.Today));
        _historyToday.AccessibleName = "历史范围 今日";
        _historyToday.Margin = new Padding(1, 0, 1, 0);
        _historyAll = Button("全部日期", () => SelectHistoryScopeAsync(RouterHistoryRangeKind.All));
        _historyAll.AccessibleName = "历史范围 全部";
        _historyAll.Margin = new Padding(1, 0, 1, 0);
        SyncHistoryScopeButtons();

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
        _historyLeft = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 3, RowCount = 1 };
        _historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        _historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        _historyLeft.ColumnStyles.Add(new(SizeType.Percent, 100));
        _historyLeft.RowStyles.Add(new(SizeType.Percent, 100));
        _historyLeft.Controls.Add(_historyHeading, 0, 0);
        _historyLeft.Controls.Add(_scopeFlow, 1, 0);
        _historyLeft.Controls.Add(_historySummary, 2, 0);
        _export = IconButton(RouterButtonIcon.Export, "导出 CSV", ExportAsync);
        _historyActions = Flow(_historyNext, _historyPage, _historyPrevious, _export, _filterToggle);
        _historyActions.FlowDirection = FlowDirection.RightToLeft;
        _timingSummary.TextAlign = ContentAlignment.MiddleRight;
        _timingSummary.Dock = DockStyle.Fill;
        _timingSummary.Margin = Padding.Empty;
        var right = new UiPanel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        right.Controls.AddRange([_historyActions, _timingSummary]);
        _historyHeader = Header(_historyLeft, right, 264);
        _historyBody.Controls.Add(_historyHeader, 0, 0);
        // Filters replace the timing row in place. Keep a single header and a fixed table origin.
        _historyTools.Controls.Add(_historyMetrics);
        _historyBody.Controls.Add(_historyTools, 0, 1);
        _historyMetrics.ZeroEditorScriptsClicked += async (_, _) => await FilterZeroEditorScriptsAsync();
        _historyMetrics.PointerTooltipChanged += (_, _) => _tips.Set(_historyMetrics, _historyMetrics.PointerTooltip);
        Options(_kind, [("all", "全部类型"), ("compile", "编译"), ("editmode", "EditMode"), ("playmode", "PlayMode"), ("script", "脚本")]);
        Options(_outcome, [("finished", "全部结果"), ("completed", "成功"), ("failed", "失败"), ("cancelled", "取消")]);
        Options(_day, [("all", "全部日期"), (PickDateKey, "指定日期…")]);
        _day.SelectionChangeCommitted += async (_, _) =>
        {
            if (Key(_day) == PickDateKey) await ApplyHistoryFiltersAsync();
        };
        var search = new RouterSurface { Input = true, Width = 166, Height = 30, Padding = new Padding(8, 6, 8, 6) };
        _query.Dock = DockStyle.Fill; _query.BorderStyle = BorderStyle.None; search.Controls.Add(_query);
        _filters = Flow(_kind, _outcome, _day, search, Button("筛选", () => ApplyHistoryFiltersAsync(), RouterButtonKind.Primary));
        _filters.Visible = false;
        _historyTools.Controls.Add(_filters);

        _history.EmptyTitle = "正在读取历史…"; _history.EmptyDetail = "";
        _history.Columns.AddRange(
            Column("createdLocal", "提交时间", 96),
            Column("task", "任务", 270),
            Column("source", "来源", 83),
            Column("state", "结果", 76),
            Column("executionSeconds", "占用", 72),
            Column("cleanupVerified", "释放", 55));
        Align(_history.Columns["state"]!, DataGridViewContentAlignment.MiddleCenter);
        Align(_history.Columns["executionSeconds"]!, DataGridViewContentAlignment.MiddleRight);
        Align(_history.Columns["cleanupVerified"]!, DataGridViewContentAlignment.MiddleCenter);
        _history.Columns[0].DefaultCellStyle.ForeColor = UiTokens.Muted;
        _history.Columns["source"]!.DefaultCellStyle.ForeColor = UiTokens.TextSecondary;
        _history.CellDoubleClick += (_, e) => { if (e.RowIndex >= 0) ShowRecord(_history.Rows[e.RowIndex]); };
        _history.CellPainting += PaintHistoryStatus;
        _history.Margin = Padding.Empty;
        _historyBody.Controls.Add(_history, 0, 2);
        _historySection = Section("历史");
        _historySection.Margin = Padding.Empty;
        _historySection.Controls.Add(_historyBody);
        _body.Controls.Add(_historySection, 0, 4);
    }

    private float _historyLogicalHeight;

    private void ApplyPanelLayout(Action change) =>
        UiPaint.ApplyLayout(_body, change, _historyBody, _historyTools, _historyHeader, _historyLeft,
            _historyActions, _scopeFlow, _queueActions, _queue, _history);

    private void ApplyDensity()
    {
        _detailsToggle.Text = _details ? "收起" : "明细";
        _scopeFlow.Visible = true;
        _queueActions.Visible = _details;
        var verifyDegraded = _verifySupport == VerifySupportState.Supported
            && _verifyObservation != VerifyObservationState.Fresh;
        _freshness.Visible = _details || !_available || _snapshot?.IsFresh(NowUtc()) != true || verifyDegraded || _instanceSyncPending;
        _filters.Visible = _details && _filtersVisible;
        _historySummary.Visible = true;
        _historySummary.Margin = Padding.Empty;
        _historyActions.Visible = _details;
        _timingSummary.Visible = !_details;
        _queue.Columns["priority"]!.Visible = _queue.Columns["source"]!.Visible = _details;
        _queue.Columns["wait"]!.DefaultCellStyle.ForeColor = _details ? UiTokens.Accent : UiTokens.Muted;
        _history.Columns["source"]!.Visible = _history.Columns["cleanupVerified"]!.Visible = _details;
        var submitted = _history.Columns["createdLocal"]!;
        submitted.DisplayIndex = _details ? 0 : 1;
        Align(submitted, _details ? DataGridViewContentAlignment.MiddleLeft : DataGridViewContentAlignment.MiddleRight);
        _queue.SetColumnLayout(_popoverScale, _details ? [] : [("wait", 78)]);
        _history.SetColumnLayout(_popoverScale, _details ? [] : [("createdLocal", 82), ("executionSeconds", 78)]);
        foreach (var grid in new[] { _queue, _history })
        {
            grid.CellBorderStyle = _details ? DataGridViewCellBorderStyle.SingleHorizontal : DataGridViewCellBorderStyle.None;
            grid.DefaultCellStyle.Padding = new Padding((int)Math.Round((_details ? 6 : 1) * _popoverScale), 0,
                (int)Math.Round((_details ? 6 : 1) * _popoverScale), 0);
        }
        _primaryDetail.Visible = _details && _primaryLogicalHeight is 78 or 98;
    }

    internal async Task SetDetailsAsync(bool enabled)
    {
        if (_controlling || _details == enabled || IsDisposed) return;
        CancelSwitch();
        _tips.Hide();
        if (!_pinned) RequestPinChange(true, activate: false);
        var resetQueue = !enabled && _queueOffset != 0;
        SetDensity(enabled);
        if (_snapshot is null || !_available) return;
        var queue = !_queueReady || (!_inlineQueue && _queuePageSize != PageRows(_queue)) || resetQueue
            ? RefreshQueueAsync(userInitiated: true) : Task.CompletedTask;
        await Task.WhenAll(queue, TryShowCachedPage() ? Task.CompletedTask : HistoryAsync());
    }

    private void SetDensity(bool enabled)
    {
        _details = enabled;
        if (!enabled)
        {
            CancelPrefetch();
            _filtersVisible = false;
            ((RouterButton)_filterToggle).Selected = false;
            _kind.SelectedIndex = _outcome.SelectedIndex = 0;
            _query.Clear();
            _historyOffset = _queueOffset = 0;
        }
        ApplyPanelLayout(() =>
        {
            ApplyDensity();
            SyncBodyLayout();
            UpdateControls();
        });
    }

    private void FormatPreviewCell(object? sender, DataGridViewCellFormattingEventArgs e)
    {
        if (sender is not RouterGrid grid || e.RowIndex < 0 || e.ColumnIndex < 0 || e.Value is not string value) return;
        var column = grid.Columns[e.ColumnIndex].Name;
        if (!_details && column == "createdLocal" && value.Length == 11 && value[5] == ' '
            && _historyScope != RouterHistoryRangeKind.All)
            e.Value = value[6..];
        else if (!_details && column == "wait" && value.Length > 0 && value != "—")
            e.Value = "已等 " + value;
        else if (column == "task" && grid.Rows[e.RowIndex].Tag is JsonElement task
            && RouterJson.Text(task, "projectName") is { Length: > 0 } project
            && value.StartsWith(project + " · ", StringComparison.Ordinal))
            e.Value = RouterTaskPresentation.ProjectCaption(project) + value[project.Length..];
        else if (column == "source")
        {
            var splitAt = value.IndexOf(" · ", StringComparison.Ordinal);
            var source = splitAt is > 0 and < 32 ? value[..splitAt] : value;
            e.Value = source == "verify-router" ? "验证池" : source;
        }
    }

    // Use the same controls, anchors and column order for a glance and for in-place detail.
    private void SyncBodyLayout()
    {
        if (_layingOutBody || IsDisposed || Disposing || _historySection is null || _historySection.IsDisposed) return;
        var showVerifySection = _verifySupport == VerifySupportState.Supported;
        var collapseForDisconnect = !_available && _viewFailureNotice.Length > 0 && !HasRetainedVerifyView;
        var layout = new BodyLayout(_body.ClientSize, _popoverScale, _project != RouterMonitorClient.AllProjects,
            collapseForDisconnect, _primaryLogicalHeight,
            showVerifySection ? _verifyBoard.DesiredLogicalHeight : 0,
            _queueReady && _queueTotal == 0 && _snapshot?.QueuedCount == 0,
            _direct is { } task && (task.Headline.Accent == UiTokens.Warning || task.Headline.Accent == UiTokens.Negative),
            _details, _filtersVisible, _historyScope, _customHistoryDay);
        if (_lastBodyLayout == layout) return;
        _layingOutBody = true;
        _body.SuspendLayout();
        try
        {
            var s = Math.Max(1f, _popoverScale);
            var height = Math.Max(1f, _body.ClientSize.Height / s);
            var filtered = layout.Filtered;
            var single = filtered && !_sharedWorkspace;
            var disconnected = layout.Disconnected;
            var pool = !single && !disconnected && layout.Pool > 0;
            var empty = layout.Empty;
            var primary = single ? 0f : _primaryLogicalHeight;
            if (primary > 120) primary = Math.Min(primary, height >= 455 ? 162 : 105);
            var urgent = layout.Urgent;
            var current = !single || disconnected ? 0f : _details ? 104f : urgent ? 98f : 78f;
            var verify = pool ? _verifyBoard.DesiredLogicalHeight + 24f : 0;
            // Reserve the headers and at least one whole row in each visible table.
            // Compute from the target dimensions even when the parent is suspended.
            if (!single && primary > 100 && !empty)
                primary = Math.Min(primary, Math.Max(80, height - verify - 242));
            var available = Math.Max(0, height - primary - current - verify);
            var previewQueue = 56f + QueuePreviewRows * UiTokens.RowHeight;
            var queue = empty ? 54f : !_details ? previewQueue
                : _sharedWorkspace ? previewQueue + 28f : Math.Clamp(available * .46f, 136f, 270f);
            var minimum = _details ? 134f : 162f;
            if (available - queue < minimum) queue = Math.Max(empty ? 54f : _details ? 110f : 84f, available - minimum);
            if (disconnected) queue = 0;
            _historyLogicalHeight = available - queue;
            _history.ColumnHeadersVisible = _details;
            _historyHeading.Text = !_details && _historyScope == RouterHistoryRangeKind.Day
                ? _customHistoryDay
                : "历史";
            _primarySection.Visible = !single;
            if (_direct is { } direct)
            {
                direct.Section.Visible = single && !disconnected;
                direct.Source.Visible = _details;
                direct.Detail.Visible = _details || urgent;
            }
            _verifySection.Visible = pool;
            _queueSection.Visible = _historySection.Visible = !disconnected;
            _inlineQueue = empty;
            _queueEmpty.Visible = empty;
            _queue.Visible = !empty;
            _queue.ColumnHeadersVisible = _details && !empty;
            SetHeight(0, primary);
            SetHeight(1, current);
            SetHeight(2, verify);
            SetHeight(3, queue);
            _lastBodyLayout = layout;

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
        if (_direct is not { } card) return;
        card.Headline.Text = fresh ? RouterJson.Text(snapshot.View, "headline", "状态未确认") : "状态未确认";
        card.Headline.Accent = RouterVisualPalette.State(fresh ? RouterJson.Text(snapshot.View, "tone") : "warning");
        var hasWindow = RouterMonitorClient.HasActiveEditorWindow(snapshot.View);
        var active = RouterJson.IsHex(RouterJson.Text(snapshot.View, "requestId"), 32) || hasWindow;
        var taskHeading = RouterTaskPresentation.Heading(RouterJson.Text(snapshot.View, "task"));
        card.Title.Text = active ? taskHeading.Title : "";
        _tips.Set(card.Title, taskHeading.Original); card.Title.AccessibleDescription = taskHeading.Original;
        var owner = RouterJson.Text(RouterJson.Field(snapshot.View, "owner"), "label");
        card.Time.Text = active ? ElapsedText(snapshot.View, fresh) : "";
        card.Source.Text = string.IsNullOrWhiteSpace(owner) ? "" : "来源   " + RouterTaskPresentation.Source(owner);
        _tips.Set(card.Source, owner); card.Source.AccessibleDescription = owner;
        var observation = Observation(snapshot.View);
        var progress = fresh ? RouterJson.Text(snapshot.View, "progressClock") : "";
        var detailText = string.Join("  ·  ", new[] { progress, observation.Length == 0 ? taskHeading.Context : observation }
            .Where(text => !string.IsNullOrWhiteSpace(text)));
        if (!_details && observation.Length > 0) detailText = observation;
        card.Detail.Text = !active && string.IsNullOrWhiteSpace(detailText)
            ? (fresh ? "当前无运行中任务" : "")
            : detailText;
        _tips.Set(card.Detail, JoinDetails(taskHeading.Context, progress, observation));
        _tips.Set(card.Headline, observation);
        _tips.Set(card.Time, progress);
    }

    private void SyncProjectPicker(RouterSnapshot snapshot)
    {
        // A slot or primary project already identifies itself. Name a selection
        // from the overflow list here when it has no corresponding visible tile.
        var showName = _project != RouterMonitorClient.AllProjects && _project != _primaryProjectKey && SelectedSlot is null;
        var name = showName && snapshot.Projects.ValueKind == JsonValueKind.Array
            ? RouterJson.Text(snapshot.Projects.EnumerateArray().FirstOrDefault(p => RouterJson.Text(p, "key") == _project), "name")
            : "";
        var caption = RouterTaskPresentation.ProjectCaption(name);
        _more.Icon = showName ? RouterButtonIcon.None : RouterButtonIcon.More;
        _more.Text = showName ? (caption.Length > 9 ? caption[..8] + "…" : caption) + " ▾" : "更多项目";
        _more.Selected = showName;
        _tips.Set(_more, showName ? name : "更多项目");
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
        UiPaint.ClearMenu(_projectsMenu);
        if (_snapshot is { Projects.ValueKind: JsonValueKind.Array } snapshot)
        {
            foreach (var row in OrderedProjects(snapshot.Projects))
            {
                var key = RouterJson.Text(row, "key");
                var name = RouterJson.Text(row, "name");
                if (!RouterJson.IsHex(key, 64) || name.Length == 0) continue;
                var slotId = _lastGoodSlotRegistry.ResolveSlotIdForProject(row);
                var slotLabel = slotId is not null ? _lastGoodSlotRegistry.ResolveDisplayLabel(slotId) : null;
                var caption = !string.IsNullOrWhiteSpace(slotLabel)
                    ? slotLabel
                    : RouterTaskPresentation.ProjectCaption(name);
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
        if (_controlling || Switching || _historyScope == scope) return;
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

    private void SetFiltersVisible(bool visible)
    {
        if (_filtersVisible == visible) return;
        ApplyPanelLayout(() =>
        {
            _filtersVisible = _filters.Visible = ((RouterButton)_filterToggle).Selected = visible;
            SyncBodyLayout();
        });
    }

    private async Task FilterZeroEditorScriptsAsync()
    {
        if (_controlling || Switching || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        SetFiltersVisible(true);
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
        if (_controlling || Switching || _modal || IsDisposed) return;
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
        _committedHistoryMetrics = null;
        _committedHistoryMetricsTooltip = "";
        _historyMetrics.Visible = false;
        _historyMetrics.Update(new(0, 0, 0, null, "", ""), "");
        _timingSummary.Text = "";
        _historyBody.RowStyles[1].Height = 0;
    }

    private void SyncHistoryMetricsLayout(bool performLayout = true)
    {
        var compact = _historyLogicalHeight < (_sharedWorkspace ? 144 : 205);
        _historyMetrics.SetLayout(preview: !_details, compact: compact);
        var filters = _details && _filtersVisible;
        _tips.Set(_historySummary, _details ? _historyMetrics.TimingSummary : "");
        var desired = _historyMetrics.DesiredLogicalHeight;
        var space = _historyLogicalHeight - (_details ? 98 : 72);
        var row = _details ? Math.Max(34, desired) : desired;
        _historyMetrics.Visible = !filters && desired > 0 && space >= row;
        // A dock-filled child ignores Margin inside a Panel. Pad the host so a
        // compact timing strip stays one line while filters keep the same origin.
        _historyTools.Padding = filters || desired == 0 ? Padding.Empty
            : new Padding(0, 0, 0, (int)Math.Round((row - desired + 4) * _popoverScale));
        var height = (filters || space >= row ? row : 0) * _popoverScale;
        if (Math.Abs(_historyBody.RowStyles[1].Height - height) < .5f) return;
        _historyBody.RowStyles[1].Height = height;
        if (performLayout) _historyBody.PerformLayout();
    }

    private void ApplyHistoryMetrics(RouterDailyThroughput throughput, string tooltip)
    {
        _historyMetrics.Update(throughput, tooltip);
        _timingSummary.Text = _historyMetrics.TimingSummary;
        SyncHistoryMetricsLayout();
    }

    private void PopulateHistoryRows(IReadOnlyList<JsonElement> items, string selectedHistory) =>
        _history.BindRows(items, selectedHistory, static (row, data) =>
        {
            var rawTime = RouterJson.HistoryCreatedLocal(data);
            var rawSource = RouterJson.Text(data, "source", RouterJson.Text(data, "threadId"));
            var task = RouterJson.HistoryTask(data);
            RouterGrid.SetCell(row.Cells[0], SubmittedTime(rawTime), rawTime);
            RouterGrid.SetCell(row.Cells[1], task, task);
            RouterGrid.SetCell(row.Cells[2], RouterTaskPresentation.Source(rawSource), rawSource);
            RouterGrid.SetCell(row.Cells[3], ResultName(data));
            RouterGrid.SetCell(row.Cells[4], RouterTaskPresentation.FormatCellDuration(
                RouterJson.Number(data, "occupiedSeconds") ?? RouterJson.Number(data, "executionSeconds")),
                TimingDetails(data, includeSectionHeaders: false));
            RouterGrid.SetCell(row.Cells[5], RouterJson.Boolean(data, "cleanupVerified") ? "✓" : "待确认");
        });

    private async Task ExportAsync()
    {
        if (_snapshot is null || Switching) return;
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
        var verifySlot = "";
        var verifyMode = "";
        var verifyFiles = "";
        var verifyReason = "";
        var verifyError = "";
        if (VerifyHistory.IsPoolRow(row))
        {
            var slotLabel = RouterJson.Text(row, "slotLabel");
            var slotId = RouterJson.Text(row, "slotId");
            verifySlot = slotLabel.Length > 0 && slotId.Length > 0 && !string.Equals(slotLabel, slotId, StringComparison.OrdinalIgnoreCase)
                ? $"槽位  {slotLabel} ({slotId})"
                : (slotLabel.Length > 0 ? "槽位  " + slotLabel : slotId.Length > 0 ? "槽位  " + slotId : "");
            var verifyOnly = RouterJson.Boolean(row, "verifyOnly");
            var landed = RouterJson.Number(row, "landedChangeset") is { } lcs ? (int)lcs : (int?)null;
            var baseCs = RouterJson.Number(row, "baseChangeset") is { } bcs ? (int)bcs : (int?)null;
            var modeText = verifyOnly ? "仅验" : landed is { } cs ? $"签入 cs:{cs}" : "验证提交";
            verifyMode = baseCs is { } b ? $"模式  {modeText} · 基线 cs:{b}" : $"模式  {modeText}";
            var fileCount = RouterJson.Integer(row, "fileCount");
            if (fileCount > 0) verifyFiles = $"改动  {fileCount} 个文件";
            var reasonCode = RouterJson.Text(row, "reasonCode");
            if (reasonCode.Length > 0) verifyReason = "原因码  " + reasonCode;
            var error = RouterJson.Text(row, "error");
            if (error.Length > 0) verifyError = "错误  " + error;
        }
        var basic = JoinDetails(
            "── 基本信息",
            $"结果  {ResultName(row)}",
            $"提交  {submitted}",
            $"资源释放  {released}",
            verifySlot,
            verifyMode,
            verifyFiles,
            source.Length > 0 ? "来源  " + source : "",
            provenance.Length > 0 ? "来源标识  " + provenance : "",
            verifyReason,
            verifyError);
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
        "verification_failed" => "验证失败",
        "candidate_base_drift" => "基线漂移",
        "preflight_failed" => "预检失败",
        "slot_dirty" => "槽位待清",
        "slot_reclaim_failed" => "回收失败",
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
        if (!includeSectionHeaders)
        {
            if (RouterJson.Text(row, "failureClass") == "dispatch_preflight_failed")
                return JoinDetails("原生操作未执行", RouterJson.Number(row, "dispatchRecoveryWaitSeconds") is null
                    ? "" : "派发恢复等待 " + Seconds(row, "dispatchRecoveryWaitSeconds"));
            var parts = new List<string>();
            foreach (var (key, title) in new[] { ("queueSeconds", "排队"), ("executionSeconds", "执行"), ("cleanupSeconds", "清理") })
                if (RouterJson.Number(row, key) is double seconds) parts.Add(title + " " + RouterTaskPresentation.FormatDuration(seconds));
            return parts.Count > 1 ? string.Join("  ·  ", parts) : "";
        }
        if (VerifyHistory.IsPoolRow(row))
        {
            var verifyLines = new List<string> { "── 阶段耗时" };
            verifyLines.Add($"排队 {Seconds(row, "queueSeconds")}");
            verifyLines.Add($"验证执行 {Seconds(row, "executionSeconds")}");
            if (RouterJson.Number(row, "gateWaitSeconds") is not null)
                verifyLines.Add($"签入等锁 {Seconds(row, "gateWaitSeconds")}");
            return string.Join(Environment.NewLine, verifyLines);
        }
        var lines = new List<string> { "── 阶段耗时" };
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
            lines.Add("");
            lines.Add("── 槽位时间拆解");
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
