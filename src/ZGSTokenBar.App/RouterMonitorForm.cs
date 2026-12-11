using System.Text;
using System.Text.Json;
using System.Globalization;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal enum RouterMonitorTab { Overview, QueueAndHistory }

/// <summary>Native presentation only. All execution, fairness and release decisions belong to Router.</summary>
internal sealed class RouterMonitorForm : MonitorPanelForm
{
    private static readonly TimeSpan HistoryRefreshInterval = TimeSpan.FromMinutes(1);
    private const int MaxPageRows = 20;
    private static readonly TimeSpan HistoryRetryInterval = TimeSpan.FromSeconds(10);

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

    // Tab 1: Overview (Primary Workspace + Verify Board + Recent Feed)
    private readonly TableLayoutPanel _overviewPage;
    private readonly RouterSurface _primarySection;
    private readonly Label _primaryHeading = Label("主工作区", 64);
    private readonly Label _primaryProjectTag = Label("", 120);
    private readonly RouterStatusBadge _primaryHeadline = new() { Text = "读取中", Margin = Padding.Empty };
    private readonly RouterButton _primaryQueueBadge;
    private readonly Button _overviewMenuButton;
    private readonly ContextMenuStrip _overviewMenu = new() { ShowImageMargin = false };
    private readonly ToolStripMenuItem _overviewStop, _overviewCancel, _overviewRelease;
    private readonly TableLayoutPanel _primarySingle;
    private readonly Label _primaryTask = Label("", 560);
    private readonly Label _primaryElapsed = Label("", 130);
    private readonly Label _primaryDetail = Label("", 720);
    private readonly Label _primaryAlert = Label("", 720);
    private readonly RouterGrid _active = Grid();
    private readonly RouterVerifyBoard _verifyBoard = new() { Dock = DockStyle.Fill };
    private readonly RouterRecentFeed _recentFeed = new() { Dock = DockStyle.Fill };
    private string _primaryProjectKey = "";
    private JsonElement _primaryView;
    private int _primaryLogicalHeight = 104;
    private IReadOnlyList<RouterRecentItem> _recentFallbackItems = [];

    // Tab 2: Queue & History (Unified project dropdown + optional single-project header + Queue + History)
    private readonly TableLayoutPanel _detailsPage;
    private readonly RouterCombo _projectPicker = new() { Width = 236 };
    private readonly Label _projectPickerHint = Label("选择单个项目可操作队列与导出 CSV", 340);
    private readonly RouterButton _backToAllButton;
    private readonly FlowLayoutPanel _backToAllFlow;
    private readonly RouterSurface _currentSection;
    private readonly RouterStatusBadge _headline = new() { Text = "读取中", Margin = Padding.Empty };
    private readonly Label _metrics = Label("", 420);
    private readonly Label _task = Label("", 760);
    private readonly Label _detail = Label("", 760);
    private readonly Label _source = Label("", 760);
    private readonly Label _notice = Label("", 760);
    private readonly Label _queuePage = Label("", 180);
    private readonly Label _historyPage = Label("", 180);
    private readonly RouterGrid _queue = Grid();
    private readonly RouterGrid _history = Grid();
    private const string PickDateKey = "pick-date";
    private readonly ComboBox _kind = Combo(110), _outcome = Combo(110), _day = Combo(135);
    private readonly TextBox _query = new() { Width = 190, MaxLength = 160, PlaceholderText = "搜索任务或对话" };
    private readonly ToolStripMenuItem _cancel, _release, _nativeStop;
    private readonly Button _queueCancel, _top, _up, _down, _currentMenuButton, _filterToggle, _export, _queuePrevious, _queueNext, _historyPrevious, _historyNext;
    private readonly RouterButton _historyToday, _historyAll;
    private readonly ContextMenuStrip _currentMenu = new() { ShowImageMargin = false };
    private readonly TableLayoutPanel _root;
    private readonly Panel _pageHost = new() { Dock = DockStyle.Fill, Margin = Padding.Empty };
    private readonly TableLayoutPanel _summary;
    private readonly TableLayoutPanel _singleTask;
    private readonly FlowLayoutPanel _filters;
    private readonly Label _currentHeading = Label("当前", 52), _queueHeading = Label("排队", 120), _historyHeading = Label("历史", 40), _historySummary = Label("", 260);
    private readonly RouterHistoryMetricsStrip _historyMetrics = new() { Dock = DockStyle.Fill, Margin = new Padding(0, 0, 0, 4), Visible = false };
    private readonly TableLayoutPanel _historyBody;

    private readonly ToolTip _tips = new() { InitialDelay = 450, ReshowDelay = 150, AutoPopDelay = 12000 };
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private RouterSnapshot? _snapshot;
    private RouterMonitorTab _activeTab;
    private bool _refreshing, _refreshHistoryRequested, _controlling, _available, _disposed, _syncingProjectPicker;
    private int _queueOffset, _historyOffset, _generation, _historyGeneration, _queuePageSize = 3, _historyPageSize = 5, _queueTotal, _historyTotal, _metricsLogicalHeight;
    private bool _modal, _filtersVisible;
    private DateTimeOffset _historyReadAt, _historyAttemptAt;
    private readonly RouterHistoryBuffer _historyBuffer = new();
    private readonly Dictionary<string, string> _historySignatures = new(StringComparer.Ordinal);
    private readonly Dictionary<string, JsonElement> _historyDaysByScope = new(StringComparer.Ordinal);
    private CancellationTokenSource? _historyRequest, _queueRequest, _prefetchRequest;
    private Task<JsonElement>? _historyLoad, _prefetchLoad;
    private string _historyLoadKey = "", _prefetchKey = "";
    private int _historyLoadOffset = -1, _historyLoadLimit, _queueGeneration;
    private bool _queueLoading, _applyingQueue, _queueReady, _historyDeferredWhileHidden;
    private bool _presentWarmHistory;
    private string _viewFailureNotice = "";
    private string _historySignature = "";
    private RouterDailyThroughput? _committedHistoryMetrics;
    private string _committedHistoryMetricsTooltip = "";
    private RouterHistoryRangeKind _historyScope = RouterHistoryRangeKind.Today;
    private string _customHistoryDay = "all";
    private string _project;
    private string _detailsProject;

    internal event EventHandler<string>? HistoryScopeChanged;
    internal RouterMonitorTab ActiveTab => _activeTab;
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
        _detailsProject = _project;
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
        BackColor = UiTokens.CardSurface;
        ForeColor = Color.FromArgb(229, 234, 243);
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

        // Shared font setup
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

        // ───────────────────────── Tab 1: Overview Page ─────────────────────────
        _overviewPage = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 3 };
        _overviewPage.ColumnStyles.Add(new(SizeType.Percent, 100));
        _overviewPage.RowStyles.Add(new(SizeType.Absolute, _primaryLogicalHeight));
        _overviewPage.RowStyles.Add(new(SizeType.Absolute, 240));
        _overviewPage.RowStyles.Add(new(SizeType.Percent, 100));

        // Section A: Primary Workspace card
        _primaryHeading.Height = _primaryProjectTag.Height = 25;
        _primaryHeading.AutoSize = true;
        _primaryProjectTag.AutoSize = true;
        _primaryHeading.Margin = Padding.Empty;
        _primaryProjectTag.Margin = new Padding(6, 0, 8, 0);
        _primaryElapsed.TextAlign = ContentAlignment.MiddleRight;
        _primaryTask.Dock = _primaryElapsed.Dock = _primaryDetail.Dock = _primaryAlert.Dock = DockStyle.Fill;
        _primaryTask.Margin = _primaryElapsed.Margin = _primaryDetail.Margin = _primaryAlert.Margin = Padding.Empty;

        _primaryQueueBadge = Button("排队 0", async () =>
        {
            if (_primaryProjectKey.Length > 0)
                await OpenDetailsForProjectAsync(_primaryProjectKey);
            else
                await SelectTabAsync(RouterMonitorTab.QueueAndHistory);
        });
        _primaryQueueBadge.AccessibleName = "查看主工作区排队";
        _primaryQueueBadge.Visible = false;
        _primaryQueueBadge.Margin = new Padding(0, 0, 4, 0);

        _overviewMenuButton = IconButton(RouterButtonIcon.More, "主工作区操作", () =>
        {
            _overviewMenu.Show(_overviewMenuButton!, new Point(0, _overviewMenuButton!.Height));
            return Task.CompletedTask;
        });
        _overviewStop = MenuItem("停止并收尾", () => PrimaryControlAsync("stop"));
        _overviewCancel = MenuItem("请求取消", () => PrimaryControlAsync("cancel"));
        _overviewRelease = MenuItem("复检清理", () => PrimaryControlAsync("release"));
        _overviewMenu.Items.AddRange([_overviewStop, _overviewCancel, _overviewRelease]);

        _active.AccessibleName = "当前项目任务";
        _active.Visible = _active.ColumnHeadersVisible = false;
        _active.Columns.AddRange(
            Column("project", "项目", 105),
            Column("task", "任务", 330),
            Column("state", "状态", 176),
            Column("elapsed", "用时", 98));
        _active.Columns["project"]!.AutoSizeMode = _active.Columns["elapsed"]!.AutoSizeMode = DataGridViewAutoSizeColumnMode.None;
        _active.Columns["project"]!.DefaultCellStyle.ForeColor = UiTokens.Accent;
        _active.Columns["elapsed"]!.DefaultCellStyle.ForeColor = UiTokens.Info;
        Align(_active.Columns["elapsed"]!, DataGridViewContentAlignment.MiddleRight);
        _active.CellPainting += PaintActiveStatus;
        var activePager = new MonitorTablePager(_active, hideSinglePage: true);

        var primaryActions = Flow([_overviewMenuButton, _primaryQueueBadge, .. activePager.Buttons.Reverse()]);
        primaryActions.FlowDirection = FlowDirection.RightToLeft;

        var primaryLayout = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        primaryLayout.ColumnStyles.Add(new(SizeType.Percent, 100));
        primaryLayout.RowStyles.Add(new(SizeType.Absolute, 26));
        primaryLayout.RowStyles.Add(new(SizeType.Percent, 100));
        primaryLayout.Controls.Add(Header(Flow(_primaryHeading, _primaryProjectTag, _primaryHeadline), primaryActions, 170), 0, 0);

        _primarySingle = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 3 };
        _primarySingle.ColumnStyles.Add(new(SizeType.Percent, 100));
        _primarySingle.RowStyles.Add(new(SizeType.Absolute, 24));
        _primarySingle.RowStyles.Add(new(SizeType.Absolute, 20));
        _primarySingle.RowStyles.Add(new(SizeType.Absolute, 0));
        _primarySingle.Controls.Add(Header(_primaryTask, _primaryElapsed, 138), 0, 0);
        _primarySingle.Controls.Add(_primaryDetail, 0, 1);
        _primarySingle.Controls.Add(_primaryAlert, 0, 2);

        var primaryBody = new Panel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        primaryBody.Controls.AddRange([_primarySingle, _active]);
        primaryLayout.Controls.Add(primaryBody, 0, 1);

        _primarySection = RouterSurface.Section("主工作区", featured: true);
        _primarySection.Controls.Add(primaryLayout);
        _overviewPage.Controls.Add(_primarySection, 0, 0);

        // Section B: Verify Pool Live Board
        _verifyBoard.PointerTooltipChanged += (_, regionChanged) =>
        {
            if (IsDisposed || Disposing) return;
            var next = _verifyBoard.PointerTooltip;
            if (regionChanged) _tips.Hide(_verifyBoard);
            if (regionChanged || !string.Equals(_tips.GetToolTip(_verifyBoard), next, StringComparison.Ordinal))
                _tips.SetToolTip(_verifyBoard, next);
        };
        _verifyBoard.LayoutHeightChanged += (_, _) =>
        {
            if (!IsDisposed && !Disposing)
            {
                if (!_pinned && _verifyBoard.ExpandedSlotId is not null) RequestPinChange(true);
                SyncOverviewLayout();
            }
        };
        _verifyBoard.InspectSlotQueueRequested += async (_, slot) =>
        {
            try { await InspectVerifySlotAsync(slot); } catch { }
        };
        var verifySection = RouterSurface.Section("验证提交池");
        verifySection.Controls.Add(_verifyBoard);
        _overviewPage.Controls.Add(verifySection, 0, 1);

        // Section C: Recent Completions Feed
        _recentFeed.PointerTooltipChanged += (_, regionChanged) =>
        {
            if (IsDisposed || Disposing) return;
            var next = _recentFeed.PointerTooltip;
            if (regionChanged) _tips.Hide(_recentFeed);
            if (regionChanged || !string.Equals(_tips.GetToolTip(_recentFeed), next, StringComparison.Ordinal))
                _tips.SetToolTip(_recentFeed, next);
        };
        _recentFeed.ViewAllHistoryRequested += async (_, _) =>
        {
            try { await SelectTabAsync(RouterMonitorTab.QueueAndHistory); } catch { }
        };
        var recentSection = RouterSurface.Section("近期动态");
        recentSection.Margin = Padding.Empty;
        recentSection.Controls.Add(_recentFeed);
        _overviewPage.Controls.Add(recentSection, 0, 2);

        // ───────────────────────── Tab 2: Queue & History Page ─────────────────────────
        _detailsPage = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 4 };
        _detailsPage.ColumnStyles.Add(new(SizeType.Percent, 100));
        _detailsPage.RowStyles.Add(new(SizeType.Absolute, 38));
        _detailsPage.RowStyles.Add(new(SizeType.Absolute, 0));
        _detailsPage.RowStyles.Add(new(SizeType.Percent, 50));
        _detailsPage.RowStyles.Add(new(SizeType.Percent, 50));

        // Row 0: Unified Project Filter Bar
        _projectPicker.AccessibleName = "项目筛选";
        _projectPicker.Items.Add(new Choice(RouterMonitorClient.AllProjects, "全部项目"));
        _projectPicker.SelectedIndex = 0;
        _projectPicker.SelectionChangeCommitted += async (_, _) =>
        {
            if (_syncingProjectPicker || _controlling || IsDisposed) return;
            var picked = (_projectPicker.SelectedItem as Choice)?.Key ?? RouterMonitorClient.AllProjects;
            await SelectProjectAsync(picked);
        };
        _backToAllButton = Button("全部项目", () => SelectProjectAsync(RouterMonitorClient.AllProjects));
        _backToAllButton.AccessibleName = "回到全部项目";
        _backToAllButton.Visible = false;
        _projectPickerHint.Dock = DockStyle.Fill;
        _projectPickerHint.TextAlign = ContentAlignment.MiddleRight;
        var projectLabel = new Label
        {
            Text = "项目",
            Width = 36,
            Height = 26,
            TextAlign = ContentAlignment.MiddleLeft,
            Margin = new Padding(0, 0, 4, 0),
        };
        var toolbarRight = new Panel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        _backToAllFlow = Flow(_backToAllButton);
        _backToAllFlow.FlowDirection = FlowDirection.RightToLeft;
        _backToAllFlow.Visible = false;
        toolbarRight.Controls.Add(_projectPickerHint);
        toolbarRight.Controls.Add(_backToAllFlow);
        var projectToolbar = new RouterSurface
        {
            Dock = DockStyle.Fill,
            Input = true,
            Padding = new Padding(8, 3, 8, 3),
            Margin = new Padding(0, 0, 0, 6),
            AccessibleName = "项目筛选栏",
        };
        projectToolbar.Controls.Add(Header(Flow(projectLabel, _projectPicker), toolbarRight, 260));
        _detailsPage.Controls.Add(projectToolbar, 0, 0);

        // Row 1: Single-project Current Task card (shown only when filtering a specific project)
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
            _currentMenu.Show(_currentMenuButton!, new Point(0, _currentMenuButton!.Height));
            return Task.CompletedTask;
        });
        _currentMenuButton.Visible = _project != RouterMonitorClient.AllProjects;
        _nativeStop = MenuItem("停止并收尾", () => CurrentControlAsync("stop"));
        _cancel = MenuItem("请求取消", () => CurrentControlAsync("cancel"));
        _release = MenuItem("复检清理", () => CurrentControlAsync("release"));
        _currentMenu.Items.AddRange([_nativeStop, _cancel, _release]);

        var currentActions = Flow(_currentMenuButton);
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
        _detailsPage.Controls.Add(_currentSection, 0, 1);

        // Row 2: Queue section
        _queue.EmptyTitle = "正在读取队列…"; _queue.EmptyDetail = "";
        _queue.Columns.AddRange(
            Column("task", "任务", 230),
            Column("priority", "优先级", 72),
            Column("source", "来源对话", 190),
            Column("wait", "等待", 80));
        _queue.Columns["priority"]!.MinimumWidth = 56;
        Align(_queue.Columns["priority"]!, DataGridViewContentAlignment.MiddleCenter);
        Align(_queue.Columns["wait"]!, DataGridViewContentAlignment.MiddleRight);
        _queue.CellPainting += PaintQueuePriority;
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
        queueBody.Controls.Add(Header(Flow(_queueHeading), queueActions, 244), 0, 0);
        _queue.Margin = Padding.Empty;
        queueBody.Controls.Add(_queue, 0, 1);
        var queueSection = Section("排队");
        queueSection.Margin = new Padding(0, 0, 0, 8);
        queueSection.Controls.Add(queueBody);
        _detailsPage.Controls.Add(queueSection, 0, 2);

        // Row 3: History section
        _kind.Width = _outcome.Width = 92; _day.Width = 184; _query.Width = 152;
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
            _filters!.Visible = _filtersVisible;
            _historyBody.RowStyles[2].Height = _filtersVisible ? 34 * _popoverScale : 0;
            ((RouterButton)_filterToggle!).Selected = _filtersVisible;
            SyncHistoryMetricsLayout(performLayout: false);
            _detailsPage.PerformLayout();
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
        var scopeFlow = Flow(_historyToday, _historyAll);
        scopeFlow.Dock = DockStyle.None;
        scopeFlow.AutoSize = true;
        scopeFlow.Anchor = AnchorStyles.Left;
        scopeFlow.Margin = new Padding(8, 0, 8, 0);
        var historyLeft = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 3, RowCount = 1 };
        historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        historyLeft.ColumnStyles.Add(new(SizeType.AutoSize));
        historyLeft.ColumnStyles.Add(new(SizeType.Percent, 100));
        historyLeft.RowStyles.Add(new(SizeType.Percent, 100));
        historyLeft.Controls.Add(_historyHeading, 0, 0);
        historyLeft.Controls.Add(scopeFlow, 1, 0);
        historyLeft.Controls.Add(_historySummary, 2, 0);
        _export = IconButton(RouterButtonIcon.Export, "导出 CSV", ExportAsync);
        _historyBody.Controls.Add(Header(historyLeft, Flow(_filterToggle, _export, _historyPrevious, _historyPage, _historyNext), 184), 0, 0);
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
        var search = new RouterSurface { Input = true, Width = 176, Height = 30, Padding = new Padding(8, 6, 8, 6) };
        _query.Dock = DockStyle.Fill; _query.BorderStyle = BorderStyle.None; search.Controls.Add(_query);
        _filters = Flow(_kind, _outcome, _day, search, Button("筛选", () => ApplyHistoryFiltersAsync(), RouterButtonKind.Primary));
        _filters.Visible = false;
        _historyBody.Controls.Add(_filters, 0, 2);

        _history.EmptyTitle = "正在读取历史…"; _history.EmptyDetail = "";
        _history.Columns.AddRange(
            Column("createdLocal", "提交时间", 115),
            Column("task", "任务", 240),
            Column("source", "来源对话", 150),
            Column("state", "结果", 90),
            Column("executionSeconds", "占用", 70),
            Column("cleanupVerified", "释放", 70));
        Align(_history.Columns["state"]!, DataGridViewContentAlignment.MiddleCenter);
        Align(_history.Columns["executionSeconds"]!, DataGridViewContentAlignment.MiddleRight);
        Align(_history.Columns["cleanupVerified"]!, DataGridViewContentAlignment.MiddleCenter);
        _history.Columns[0].DefaultCellStyle.ForeColor = UiTokens.Muted;
        _history.Columns["source"]!.DefaultCellStyle.ForeColor = UiTokens.TextSecondary;
        _history.CellDoubleClick += (_, e) => { if (e.RowIndex >= 0) ShowRecord(_history.Rows[e.RowIndex]); };
        _history.CellPainting += PaintHistoryStatus;
        _history.Margin = Padding.Empty;
        _historyBody.Controls.Add(_history, 0, 3);
        var historySection = Section("历史");
        historySection.Margin = Padding.Empty;
        historySection.Controls.Add(_historyBody);
        _detailsPage.Controls.Add(historySection, 0, 3);

        _pageHost.Controls.Add(_overviewPage);
        _pageHost.Controls.Add(_detailsPage);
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

    private long _openStamp;
    private bool _openDataPending;
    private long _openDataStamp;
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
        _palette = new(UiTokens.CardSurface);
        ApplyMonitorPalette(_palette, _task, _primaryTask);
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
        _currentMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.Input, _palette.Border, _palette.Text, _palette.Muted);
        _currentMenu.Font = Font;
        _overviewMenu.Renderer = new DarkContextMenuRenderer(_palette.Surface, _palette.Input, _palette.Border, _palette.Text, _palette.Muted);
        _overviewMenu.Font = Font;
        if (!_available && _snapshot is not null) _freshness.ForeColor = RouterVisualPalette.State("warning");
    }

    private bool IsCompactMetricsViewport() => ClientSize.Height / Math.Max(1f, _popoverScale) < 620f;

    private void SyncActiveTabVisibility(bool performLayout = true)
    {
        var overview = _activeTab == RouterMonitorTab.Overview;
        _tabOverview.Selected = overview;
        _tabDetails.Selected = !overview;
        _overviewPage.Visible = overview;
        _detailsPage.Visible = !overview;
        if (performLayout)
        {
            _pageHost.PerformLayout();
            (overview ? _overviewPage : _detailsPage).PerformLayout();
        }
    }

    private void SyncOverviewLayout(bool performLayout = true)
    {
        var primaryH = _primaryLogicalHeight * _popoverScale;
        var boardH = (_verifyBoard.DesiredLogicalHeight + 24) * _popoverScale;
        var changed = false;
        if (Math.Abs(_overviewPage.RowStyles[0].Height - primaryH) >= 0.5f)
        {
            _overviewPage.RowStyles[0].Height = primaryH;
            changed = true;
        }
        if (Math.Abs(_overviewPage.RowStyles[1].Height - boardH) >= 0.5f)
        {
            _overviewPage.RowStyles[1].Height = boardH;
            changed = true;
        }
        if (changed && performLayout) _overviewPage.PerformLayout();
    }

    private void EnsureDetailsLaidOut()
    {
        if (_pageHost.ClientSize.Width <= 0 || _pageHost.ClientSize.Height <= 0) return;
        if (_detailsPage.Size != _pageHost.ClientSize)
        {
            _detailsPage.Bounds = _pageHost.ClientRectangle;
            _detailsPage.PerformLayout();
        }
    }

    private void SyncDetailsLayout(bool performLayout = true)
    {
        var single = _project != RouterMonitorClient.AllProjects;
        var toolbarH = 38 * _popoverScale;
        var currentH = single ? 104 * _popoverScale : 0f;
        _currentSection.Visible = single;
        _backToAllButton.Visible = single;
        _backToAllFlow.Visible = single;
        _projectPickerHint.Visible = !single;
        var changed = false;
        if (Math.Abs(_detailsPage.RowStyles[0].Height - toolbarH) >= 0.5f)
        {
            _detailsPage.RowStyles[0].Height = toolbarH;
            changed = true;
        }
        if (Math.Abs(_detailsPage.RowStyles[1].Height - currentH) >= 0.5f)
        {
            _detailsPage.RowStyles[1].Height = currentH;
            changed = true;
        }
        if (changed && performLayout) _detailsPage.PerformLayout();
    }

    internal async Task SelectTabAsync(RouterMonitorTab tab)
    {
        if (_controlling || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        if (_activeTab == tab) return;

        if (tab == RouterMonitorTab.Overview)
        {
            _detailsProject = _project;
            _activeTab = RouterMonitorTab.Overview;
            SyncActiveTabVisibility();
            if (_project != RouterMonitorClient.AllProjects)
            {
                await SwitchObservedProjectAsync(RouterMonitorClient.AllProjects, keepTab: true);
            }
            else if (_snapshot is not null)
            {
                ApplyOverviewSections(_snapshot, _snapshot.IsFresh(DateTimeOffset.UtcNow));
            }
            UpdateControls();
            return;
        }

        _activeTab = RouterMonitorTab.QueueAndHistory;
        SyncActiveTabVisibility();
        SyncDetailsLayout();
        if (_project != _detailsProject)
        {
            await SwitchObservedProjectAsync(_detailsProject, keepTab: true);
        }
        else if (_snapshot is not null)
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

    private async Task OpenDetailsForProjectAsync(string projectKey)
    {
        if (_controlling || IsDisposed) return;
        if (!_pinned) RequestPinChange(true);
        _detailsProject = projectKey;
        _activeTab = RouterMonitorTab.QueueAndHistory;
        SyncActiveTabVisibility();
        if (_project != projectKey)
            await SwitchObservedProjectAsync(projectKey, keepTab: true);
        else
        {
            SyncDetailsLayout();
            await RefreshViewAsync(forceHistory: false);
        }
    }

    internal async Task InspectVerifySlotAsync(RouterVerifySlotView slot)
    {
        if (IsDisposed || Disposing || _snapshot is null) return;
        var targetKey = ResolveProjectKey(_snapshot, slot.ProjectPath, slot.SlotId);
        if (targetKey.Length == 0)
        {
            _notice.Text = $"{slot.SlotId} 暂无可切换的 Direct Core 队列记录。";
            return;
        }
        await OpenDetailsForProjectAsync(targetKey);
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

    private void PaintActiveStatus(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex < 0 || e.ColumnIndex != _active.Columns["state"]!.Index
            || _active.Rows[e.RowIndex].Tag is not Color accent) return;
        _active.PaintPill(e, accent);
    }

    private void PaintHistoryStatus(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.Graphics is not { } graphics || e.RowIndex < 0 || e.ColumnIndex < 0 || _history.Rows[e.RowIndex].Tag is not JsonElement row) return;
        var column = _history.Columns[e.ColumnIndex].Name;
        if (column is not ("state" or "cleanupVerified")) return;
        if (column == "state")
        {
            _history.PaintPill(e, RouterVisualPalette.State(RouterJson.Text(row, "outcome")));
            return;
        }
        e.Paint(e.ClipBounds, DataGridViewPaintParts.Background | DataGridViewPaintParts.SelectionBackground | DataGridViewPaintParts.Border);
        var color = RouterJson.Boolean(row, "cleanupVerified") ? UiTokens.Positive : UiTokens.Warning;
        TextRenderer.DrawText(graphics, e.FormattedValue?.ToString() ?? "", _history.Font, e.CellBounds, color,
            TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
        e.Handled = true;
    }

    internal void ApplySnapshot(RouterSnapshot snapshot)
    {
        if (_snapshot is { } previous && previous.InstanceId != snapshot.InstanceId) ResetPages(clearHistoryCache: true);
        _snapshot = snapshot;
        _project = snapshot.ProjectKey;
        if (_activeTab == RouterMonitorTab.QueueAndHistory) _detailsProject = snapshot.ProjectKey;
        _available = true;
        if (_notice.Text == _viewFailureNotice) _notice.Text = "";
        _viewFailureNotice = "";

        SyncProjectPicker(snapshot);
        var fresh = snapshot.IsFresh(DateTimeOffset.UtcNow);
        var tone = fresh ? RouterJson.Text(snapshot.View, "tone") : "warning";
        _headline.Text = fresh ? RouterJson.Text(snapshot.View, "headline", "状态未确认") : "状态未确认";
        _headline.Accent = RouterVisualPalette.State(tone);
        _headline.Invalidate();

        var verifyModel = RouterVerifyOverviewModel.Parse(fresh ? snapshot.VerifyOverview : null);
        var brandTone = tone;
        if (fresh && brandTone is "" or "idle" && verifyModel.Available)
        {
            if (verifyModel.Blocked > 0 || verifyModel.Slots.Any(s => s.State == "dirty_blocked"))
                brandTone = "negative";
            else if (verifyModel.Active > 0)
                brandTone = "running";
            else if (verifyModel.Queued > 0)
                brandTone = "waiting";
        }
        _brand.State = brandTone switch
        {
            "running" or "positive" => "running",
            "warning" => "cleanup",
            "negative" or "failed" => "attention",
            "waiting" => "waiting",
            _ => "idle",
        };
        _brand.Invalidate();

        var tabQueued = fresh ? Math.Max(snapshot.QueuedCount, RouterJson.Integer(snapshot.View, "queuedCount")) : 0;
        var nextDetailsLabel = tabQueued > 0 ? $"队列与历史 · {tabQueued}" : "队列与历史";
        if (_tabDetails.Text != nextDetailsLabel) _tabDetails.Text = nextDetailsLabel;

        ApplyDetailsCurrentTask(snapshot, fresh);
        ApplyOverviewSections(snapshot, fresh);

        if (fresh && RouterJson.Integer(snapshot.View, "queuedCount") > 0) SetEmptyTopTable(_detailsPage, _queue, false);
        _freshness.Text = fresh ? "更新于 " + snapshot.ReceivedAt.ToLocalTime().ToString("HH:mm:ss") : "数据过期 · 状态未确认";
        _freshness.ForeColor = fresh ? UiPalette.Slate400 : Color.Salmon;
        UpdateControls();
    }

    private void ApplyOverviewSections(RouterSnapshot snapshot, bool fresh)
    {
        _verifyBoard.Update(fresh ? snapshot.VerifyOverview : null);
        var verifyModel = _verifyBoard.Model;

        if (verifyModel.Available && verifyModel.RecentSubmissions.Count > 0)
        {
            var items = verifyModel.RecentSubmissions
                .Take(5)
                .Select(RouterVerifyOverviewModel.ToRecentItem)
                .ToArray();
            _recentFeed.Update(items, "验证提交池");
        }
        else if (_recentFallbackItems.Count > 0)
        {
            _recentFeed.Update(_recentFallbackItems, "近期记录");
        }
        else
        {
            _recentFeed.Update([], verifyModel.Available ? "验证提交池" : "");
        }

        // Primary Workspace card (filters out POB_Verify_* slots so they never duplicate the Verify Board)
        var verifyPaths = new HashSet<string>(
            verifyModel.Slots.Select(s => NormalizePath(s.ProjectPath)).Where(p => p.Length > 0),
            StringComparer.OrdinalIgnoreCase);
        var verifyNames = new HashSet<string>(
            verifyModel.Slots.Select(s => s.SlotId),
            StringComparer.OrdinalIgnoreCase);

        bool IsVerifySlotProject(string name, string path) =>
            name.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase)
            || verifyNames.Contains(name)
            || (path.Length > 0 && verifyPaths.Contains(NormalizePath(path)));

        var catalogRows = snapshot.Projects.ValueKind == JsonValueKind.Array
            ? OrderedProjects(snapshot.Projects)
            : [];
        var nonVerifyCatalog = catalogRows
            .Where(r => !IsVerifySlotProject(RouterJson.Text(r, "name"), RouterJson.Text(r, "projectPath")))
            .ToArray();
        var primaryRow = nonVerifyCatalog.FirstOrDefault(r => string.Equals(RouterJson.Text(r, "name"), "POB", StringComparison.OrdinalIgnoreCase));
        if (primaryRow.ValueKind == JsonValueKind.Undefined && nonVerifyCatalog.Length > 0) primaryRow = nonVerifyCatalog[0];
        if (primaryRow.ValueKind == JsonValueKind.Undefined && catalogRows.Length > 0) primaryRow = catalogRows[0];

        var primaryName = primaryRow.ValueKind == JsonValueKind.Object ? RouterJson.Text(primaryRow, "name", "POB") : "POB";
        var primaryKey = primaryRow.ValueKind == JsonValueKind.Object ? RouterJson.Text(primaryRow, "key") : "";
        var primaryPending = primaryRow.ValueKind == JsonValueKind.Object ? RouterJson.Integer(primaryRow, "pending") : 0;

        var activeByName = new Dictionary<string, RouterActiveProject>(StringComparer.OrdinalIgnoreCase);
        foreach (var act in snapshot.ActiveProjects)
        {
            var actPath = ResolveProjectPathByName(snapshot, act.Name);
            if (!IsVerifySlotProject(act.Name, actPath))
                activeByName[act.Name] = act;
        }
        var activeNonVerify = activeByName.Values.ToArray();
        var secondaryActive = activeNonVerify
            .Where(p => !string.Equals(p.Name, primaryName, StringComparison.OrdinalIgnoreCase))
            .ToArray();
        var secondaryQueuedOnly = nonVerifyCatalog
            .Where(r => !string.Equals(RouterJson.Text(r, "name"), primaryName, StringComparison.OrdinalIgnoreCase)
                && RouterJson.Integer(r, "pending") > 0
                && !activeByName.ContainsKey(RouterJson.Text(r, "name")))
            .ToArray();

        RouterActiveProject? primaryActive = activeByName.TryGetValue(primaryName, out var foundPrimary) ? foundPrimary : null;
        JsonElement primaryView = primaryActive is not null
            ? primaryActive.View
            : (string.Equals(snapshot.ProjectKey, primaryKey, StringComparison.OrdinalIgnoreCase) ? snapshot.View : default);

        _primaryProjectKey = primaryKey;
        _primaryView = primaryView;

        var showMulti = secondaryActive.Length > 0 || secondaryQueuedOnly.Length > 0;
        _active.Visible = showMulti;
        _primarySingle.Visible = !showMulti;

        if (showMulti)
        {
            var rowsToDisplay = new List<(string Name, string Task, string TaskTip, string State, Color Tone, string Elapsed, string ElapsedTip, string StateTip)>();

            // Always keep primary (POB) first, whether active or idle
            if (primaryActive is not null)
            {
                rowsToDisplay.Add(BuildActiveRow(primaryActive.Name, primaryActive.View, fresh));
            }
            else if (primaryRow.ValueKind == JsonValueKind.Object)
            {
                var idleState = fresh ? (primaryPending > 0 ? $"排队 {primaryPending}" : "空闲") : "状态未确认";
                var idleTone = fresh ? (primaryPending > 0 ? UiTokens.Accent : UiTokens.Muted) : UiTokens.Warning;
                rowsToDisplay.Add((primaryName, "当前无运行中任务", primaryName, idleState, idleTone, "—", "", idleState));
            }

            foreach (var sec in secondaryActive)
                rowsToDisplay.Add(BuildActiveRow(sec.Name, sec.View, fresh));

            foreach (var qRow in secondaryQueuedOnly)
            {
                var qName = RouterJson.Text(qRow, "name");
                var qPend = RouterJson.Integer(qRow, "pending");
                var qState = fresh ? $"排队 {qPend}" : "状态未确认";
                rowsToDisplay.Add((qName, "等待调度", qName, qState, fresh ? UiTokens.Accent : UiTokens.Warning, "—", "", qState));
            }

            var hadSelection = _active.CurrentCell is not null;
            for (var i = 0; i < rowsToDisplay.Count; i++)
            {
                var item = rowsToDisplay[i];
                var row = _active.Rows[i < _active.RowCount ? i : _active.Rows.Add()];
                row.Tag = item.Tone;
                row.SetValues(RouterTaskPresentation.ProjectCaption(item.Name), item.Task, item.State, item.Elapsed);
                row.Cells[0].ToolTipText = item.Name;
                row.Cells[1].ToolTipText = item.TaskTip;
                row.Cells[2].ToolTipText = item.StateTip;
                row.Cells[3].ToolTipText = item.ElapsedTip;
                row.Cells[3].Style.ForeColor = item.Elapsed is "—" or "用时 —" ? UiTokens.Muted : UiTokens.Info;
            }
            while (_active.RowCount > rowsToDisplay.Count) _active.Rows.RemoveAt(_active.RowCount - 1);
            if (!hadSelection) { _active.ClearSelection(); _active.CurrentCell = null; }
            _active.Invalidate();

            var extraNames = secondaryActive.Select(a => RouterTaskPresentation.ProjectCaption(a.Name))
                .Concat(secondaryQueuedOnly.Select(r => RouterTaskPresentation.ProjectCaption(RouterJson.Text(r, "name"))))
                .Take(2);
            _primaryProjectTag.Text = string.Join(" · ", new[] { RouterTaskPresentation.ProjectCaption(primaryName) }.Concat(extraNames));
            _primaryHeadline.Text = fresh ? $"{activeNonVerify.Length} 项运行中" : "状态未确认";
            _primaryHeadline.Accent = RouterVisualPalette.State(fresh ? "running" : "warning");
            _primaryHeadline.Invalidate();
            _primaryQueueBadge.Visible = false;
            _primaryLogicalHeight = Math.Clamp(54 + rowsToDisplay.Count * 28, 108, 162);
        }
        else
        {
            _primaryProjectTag.Text = RouterTaskPresentation.ProjectCaption(primaryName);
            var hasView = primaryView.ValueKind == JsonValueKind.Object;
            var hasWindow = hasView && RouterMonitorClient.HasActiveEditorWindow(primaryView);
            var hasActiveReq = hasView && RouterJson.IsHex(RouterJson.Text(primaryView, "requestId"), 32);
            var isActive = hasActiveReq || hasWindow;
            var pTone = !fresh ? "warning"
                : hasView ? RouterJson.Text(primaryView, "tone", isActive ? "running" : "idle")
                : (primaryPending > 0 ? "waiting" : "idle");
            var pHeadline = !fresh ? "状态未确认"
                : hasView ? RouterJson.Text(primaryView, "headline", isActive ? "运行中" : "空闲")
                : (primaryPending > 0 ? "等待调度" : "空闲");
            _primaryHeadline.Text = pHeadline;
            _primaryHeadline.Accent = RouterVisualPalette.State(pTone);
            _primaryHeadline.Invalidate();

            var pQueued = hasView ? RouterJson.Integer(primaryView, "queuedCount") : Math.Max(0, primaryPending - (isActive ? 1 : 0));
            _primaryQueueBadge.Visible = fresh && pQueued > 0;
            if (_primaryQueueBadge.Visible) _primaryQueueBadge.Text = $"排队 {pQueued}";

            var heading = hasView ? RouterTaskPresentation.Heading(RouterJson.Text(primaryView, "task")) : new("", "", "");
            _primaryTask.Text = isActive && heading.Title.Length > 0
                ? heading.Title
                : (fresh ? "空闲 · 当前无运行中任务" : "等待重新同步主工作区状态");
            _primaryTask.ForeColor = isActive ? UiTokens.TextStrong : UiTokens.TextSecondary;
            SetTip(_primaryTask, heading.Original);
            _primaryTask.AccessibleDescription = heading.Original;

            _primaryElapsed.Text = isActive ? ElapsedText(primaryView, fresh) : "";
            var owner = hasView ? RouterJson.Text(RouterJson.Field(primaryView, "owner"), "label") : "";
            var progress = fresh && hasView ? RouterJson.Text(primaryView, "progressClock") : "";
            var observation = hasView ? Observation(primaryView) : "";
            var detailParts = new List<string>(3);
            if (!string.IsNullOrWhiteSpace(owner)) detailParts.Add("来源 " + RouterTaskPresentation.Source(owner));
            if (!string.IsNullOrWhiteSpace(progress)) detailParts.Add(progress);
            if (!string.IsNullOrWhiteSpace(heading.Context) && observation.Length == 0) detailParts.Add(heading.Context);
            else if (!isActive && fresh && primaryRow.ValueKind == JsonValueKind.Object)
            {
                var recorded = RouterJson.Integer(primaryRow, "recorded");
                if (recorded > 0) detailParts.Add($"累计记录 {recorded:N0} 项 · 负责开发编测与主干签入");
                else detailParts.Add("主干开发、PlayMode 录屏与最终签入");
            }
            _primaryDetail.Text = string.Join("  ·  ", detailParts);
            SetTip(_primaryDetail, JoinDetails(owner, heading.Context, progress, observation));

            var showAlert = fresh && (pTone is "warning" or "negative" or "failed" or "attention" || hasWindow) && observation.Length > 0;
            _primaryAlert.Visible = showAlert;
            _primaryAlert.Text = showAlert ? "⚠ " + observation : "";
            _primaryAlert.ForeColor = pTone is "negative" or "failed" or "attention" ? UiTokens.Negative : UiTokens.Warning;
            _primarySingle.RowStyles[2].Height = showAlert ? 20 * _popoverScale : 0;
            _primaryLogicalHeight = showAlert ? 120 : 102;
        }

        SyncOverviewLayout();
    }

    private static (string Name, string Task, string TaskTip, string State, Color Tone, string Elapsed, string ElapsedTip, string StateTip) BuildActiveRow(
        string name, JsonElement view, bool fresh)
    {
        var heading = RouterTaskPresentation.Heading(RouterJson.Text(view, "task"));
        var state = fresh ? RouterJson.Text(view, "headline", "状态未确认") : "状态未确认";
        var tone = RouterVisualPalette.State(fresh ? RouterJson.Text(view, "tone") : "warning");
        var elapsed = ElapsedText(view, fresh);
        var taskTip = JoinDetails(heading.Original, RouterJson.Text(RouterJson.Field(view, "owner"), "label"));
        var stateTip = JoinDetails(state, Observation(view));
        var elapsedTip = JoinDetails(elapsed, fresh ? RouterJson.Text(view, "progressClock") : "");
        return (name, heading.Title, taskTip, state, tone, elapsed, elapsedTip, stateTip);
    }

    private void ApplyDetailsCurrentTask(RouterSnapshot snapshot, bool fresh)
    {
        var all = snapshot.ProjectKey == RouterMonitorClient.AllProjects;
        _currentMenuButton.Visible = !all;
        SyncDetailsLayout();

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
        _detail.Text = !active && string.IsNullOrWhiteSpace(detailText)
            ? (fresh ? "当前无运行中任务" : "")
            : detailText;
        SetTip(_detail, JoinDetails(taskHeading.Context, progress, observation));
        SetTip(_headline, observation);
        SetTip(_metrics, progress);
    }

    private void SyncProjectPicker(RouterSnapshot snapshot)
    {
        var ordered = snapshot.Projects.ValueKind == JsonValueKind.Array
            ? OrderedProjects(snapshot.Projects)
            : [];
        var totalPending = ordered.Sum(row => RouterJson.Integer(row, "pending"));
        var choices = new List<(string Key, string Text)>
        {
            (RouterMonitorClient.AllProjects, totalPending > 0 ? $"全部项目  ({totalPending})" : "全部项目"),
        };

        var normalProjects = ordered.Where(r => !RouterJson.Text(r, "name").StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase));
        var verifyProjects = ordered
            .Where(r => RouterJson.Text(r, "name").StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase))
            .OrderBy(r => RouterJson.Text(r, "name"), StringComparer.OrdinalIgnoreCase);

        foreach (var row in normalProjects)
        {
            var key = RouterJson.Text(row, "key");
            var name = RouterJson.Text(row, "name");
            var pending = RouterJson.Integer(row, "pending");
            var caption = RouterTaskPresentation.ProjectCaption(name);
            var label = caption == name ? name : $"{caption} ({name})";
            choices.Add((key, pending > 0 ? $"{label}  ·  {pending}" : label));
        }

        foreach (var row in verifyProjects)
        {
            var key = RouterJson.Text(row, "key");
            var name = RouterJson.Text(row, "name");
            var pending = RouterJson.Integer(row, "pending");
            var shortId = RouterVerifyOverviewModel.ShortSlotName(name);
            var label = $"验证槽 {shortId} · {name}";
            choices.Add((key, pending > 0 ? $"{label}  ·  {pending}" : label));
        }

        _syncingProjectPicker = true;
        try
        {
            SyncChoices(_projectPicker, choices, snapshot.ProjectKey);
        }
        finally
        {
            _syncingProjectPicker = false;
        }
    }

    private static string ElapsedText(JsonElement view, bool fresh)
    {
        var elapsed = fresh ? RouterJson.Text(view, "elapsed").Trim() : "";
        return "用时 " + (elapsed.Length == 0 ? "—" : elapsed);
    }

    private static string JoinDetails(params string[] lines) => string.Join(Environment.NewLine, lines.Where(text => !string.IsNullOrWhiteSpace(text)));
    private static string Observation(JsonElement view) => string.Join("  ·  ",
        new[] { RouterJson.Text(view, "detail"), RouterJson.Text(view, "error") }.Where(text => !string.IsNullOrWhiteSpace(text)));

    internal static JsonElement[] OrderedProjects(JsonElement projects) => projects.EnumerateArray()
        .OrderByDescending(row => RouterJson.Integer(row, "recorded"))
        .ThenByDescending(row => RouterJson.Integer(row, "pending"))
        .ThenBy(row => RouterJson.Text(row, "name"), StringComparer.OrdinalIgnoreCase)
        .ThenBy(row => RouterJson.Text(row, "key"), StringComparer.Ordinal).ToArray();

    private static string NormalizePath(string? path) =>
        string.IsNullOrWhiteSpace(path)
            ? ""
            : path.Trim().Replace('/', '\\').TrimEnd('\\');

    private static string ResolveProjectPathByName(RouterSnapshot snapshot, string name)
    {
        if (snapshot.Projects.ValueKind != JsonValueKind.Array) return "";
        foreach (var row in snapshot.Projects.EnumerateArray())
        {
            if (string.Equals(RouterJson.Text(row, "name"), name, StringComparison.OrdinalIgnoreCase))
                return RouterJson.Text(row, "projectPath");
        }
        return "";
    }

    private static string ResolveProjectKey(RouterSnapshot snapshot, string projectPath, string slotId)
    {
        if (snapshot.Projects.ValueKind != JsonValueKind.Array) return "";
        var normTarget = NormalizePath(projectPath);
        var fallbackByName = "";
        foreach (var row in snapshot.Projects.EnumerateArray())
        {
            var key = RouterJson.Text(row, "key");
            if (key.Length == 0) continue;
            var rowPath = NormalizePath(RouterJson.Text(row, "projectPath"));
            if (normTarget.Length > 0 && string.Equals(rowPath, normTarget, StringComparison.OrdinalIgnoreCase))
                return key;
            if (fallbackByName.Length == 0 && string.Equals(RouterJson.Text(row, "name"), slotId, StringComparison.OrdinalIgnoreCase))
                fallbackByName = key;
        }
        return fallbackByName;
    }

    internal async Task SelectProjectAsync(string key)
    {
        if (_controlling) return;
        if (!_pinned) RequestPinChange(true);
        _detailsProject = key;
        var switchedTab = _activeTab != RouterMonitorTab.QueueAndHistory;
        if (switchedTab)
        {
            _activeTab = RouterMonitorTab.QueueAndHistory;
            SyncActiveTabVisibility();
        }
        if (key == _project)
        {
            if (switchedTab)
            {
                SyncDetailsLayout();
                await RefreshViewAsync(forceHistory: false);
            }
            return;
        }
        await SwitchObservedProjectAsync(key, keepTab: true);
    }

    private async Task SwitchObservedProjectAsync(string key, bool keepTab)
    {
        if (!keepTab && key != RouterMonitorClient.AllProjects)
        {
            _activeTab = RouterMonitorTab.QueueAndHistory;
            SyncActiveTabVisibility();
        }
        _project = key;
        _generation++;
        ResetPages(clearHistoryCache: false);
        _snapshot = null; _available = false;
        _headline.Text = "读取中"; _task.Text = ""; _detail.Text = ""; _source.Text = ""; _metrics.Text = "";
        _headline.Accent = UiTokens.Muted; _headline.Invalidate();
        _currentMenuButton.Visible = key != RouterMonitorClient.AllProjects;
        SyncDetailsLayout();
        UpdateControls();
        await RefreshViewAsync(forceHistory: false);
    }

    private void CancelPrefetch()
    {
        _prefetchRequest?.Cancel();
        _prefetchRequest?.Dispose();
        _prefetchRequest = null;
        _prefetchLoad = null;
        _prefetchKey = "";
    }

    private void ResetPages(bool clearHistoryCache = true)
    {
        _queueGeneration++; _queueRequest?.Cancel(); _queueLoading = _queueReady = false;
        _queueOffset = _historyOffset = _queueTotal = _historyTotal = 0;
        _queueHeading.Text = "排队"; _historySummary.Text = "";
        if (clearHistoryCache && _historyScope == RouterHistoryRangeKind.Day)
        {
            _historyScope = RouterHistoryRangeKind.Today;
            _customHistoryDay = "all";
            SyncHistoryScopeButtons();
        }
        ClearHistoryMetrics();
        _queuePage.Text = _historyPage.Text = "";
        _queue.EmptyTitle = "正在读取队列…"; _history.EmptyTitle = "正在读取历史…";
        _queue.Rows.Clear(); _history.Rows.Clear();
        SetEmptyTopTable(_detailsPage, _queue, false);
        _historyGeneration++;
        _historyReadAt = _historyAttemptAt = default; _historySignature = "";
        _historyRequest?.Cancel(); _historyRequest?.Dispose(); _historyRequest = null;
        _historyLoad = null; _historyLoadKey = ""; _historyLoadOffset = -1;
        CancelPrefetch();
        if (clearHistoryCache)
        {
            _historyBuffer.Clear();
            _historySignatures.Clear();
            _historyDaysByScope.Clear();
            for (var i = _kind.Items.Count - 1; i >= 0; i--)
            {
                if (_kind.Items[i] is Choice choice && choice.Key == "script_no_cli")
                {
                    var wasSelected = Equals(_kind.SelectedItem, choice);
                    _kind.Items.RemoveAt(i);
                    if (wasSelected && _kind.Items.Count > 0) _kind.SelectedIndex = 0;
                }
            }
        }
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
            _detailsPage.PerformLayout();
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
        _historyBody.RowStyles[1].Height = 0;
    }

    internal void ApplyUnavailable(string message)
    {
        _available = false;
        var localQueueUnavailable = message.StartsWith("Router 监视进程在线", StringComparison.Ordinal);
        var timedOut = message.Contains("超时", StringComparison.Ordinal);
        _freshness.Text = localQueueUnavailable ? "队列暂不可用 · 状态未确认"
            : timedOut ? "响应超时 · 状态未确认"
            : "连接中断 · 状态未确认";
        _freshness.ForeColor = localQueueUnavailable || timedOut ? Color.Goldenrod : Color.Salmon;
        _headline.Text = "状态未确认"; _headline.Accent = RouterVisualPalette.State("warning"); _headline.Invalidate();
        _primaryHeadline.Text = "状态未确认"; _primaryHeadline.Accent = RouterVisualPalette.State("warning"); _primaryHeadline.Invalidate();
        if (_snapshot is { } snapshot)
        {
            ApplyDetailsCurrentTask(snapshot, fresh: false);
            ApplyOverviewSections(snapshot, fresh: false);
        }
        else
        {
            _verifyBoard.Update(null);
            _recentFeed.Update([], "");
            SyncOverviewLayout();
        }
        if (!_queueReady)
        {
            _queue.EmptyTitle = "等待连接";
            _queue.Invalidate();
        }
        if (_historyReadAt == default)
        {
            _history.EmptyTitle = "等待连接";
            _history.Invalidate();
        }
        _notice.Text = _viewFailureNotice = message;
        UpdateControls();
    }

    private static string ComputeHistorySignature(RouterSnapshot snapshot)
    {
        var recorded = 0;
        var pending = 0;
        foreach (var row in snapshot.Projects.EnumerateArray())
        {
            if (snapshot.ProjectKey != RouterMonitorClient.AllProjects && RouterJson.Text(row, "key") != snapshot.ProjectKey) continue;
            recorded += RouterJson.Integer(row, "recorded");
            pending += RouterJson.Integer(row, "pending");
        }
        return $"{snapshot.InstanceId}|{snapshot.ProjectKey}|{recorded}|{pending}|{RouterJson.Text(snapshot.View, "requestId")}";
    }

    internal async Task RefreshViewAsync(bool forceHistory = false, bool backgroundWarm = false)
    {
        if (_controlling || IsDisposed) return;
        if (_refreshing)
        {
            _refreshHistoryRequested |= forceHistory;
            return;
        }
        _refreshing = true;
        var generation = _generation;
        try
        {
            var snapshot = await _client.SnapshotAsync(_project, _stop.Token);
            if (generation == _generation && !IsDisposed)
                ApplySnapshot(snapshot);
        }
        catch (Exception e) when (Expected(e))
        {
            if (!IsDisposed && !_stop.IsCancellationRequested && generation == _generation)
            {
                var code = RecordReadFailure("current", _project ?? "", e);
                ApplyUnavailable(code switch
                {
                    "queue_unavailable" when e is RouterMonitorHttpException monitor => monitor.UserMessage,
                    "timeout" => "当前状态读取超时",
                    "api_incompatible" => "请更新 Router 监视组件",
                    _ => "当前状态读取失败",
                });
            }
        }
        finally { _refreshing = false; }

        if (IsDisposed || _stop.IsCancellationRequested) return;
        forceHistory |= _refreshHistoryRequested;
        _refreshHistoryRequested = false;
        if (generation != _generation)
        {
            await RefreshViewAsync(forceHistory, backgroundWarm);
            return;
        }
        if (!_available || _snapshot is null) return;

        var now = DateTimeOffset.UtcNow;
        var historyIdle = _historyLoad is not { IsCompleted: false };
        var signatureChanged = _historySignature != ComputeHistorySignature(_snapshot);
        if (backgroundWarm && _historyReadAt != default && signatureChanged)
            _historyDeferredWhileHidden = true;

        var overviewWithoutVerifyRecent = _activeTab == RouterMonitorTab.Overview
            && (!_verifyBoard.Model.Available || _verifyBoard.Model.RecentSubmissions.Count == 0);
        var detailsVisible = _activeTab == RouterMonitorTab.QueueAndHistory;

        var historyDue = backgroundWarm
            ? historyIdle && _historyOffset == 0 && _historyReadAt == default
            : historyIdle && _historyOffset == 0 && (detailsVisible || overviewWithoutVerifyRecent) && (_historyReadAt == default
                || !InteractionOpen && ((_historyDeferredWhileHidden && signatureChanged)
                    || (now - _historyAttemptAt >= HistoryRetryInterval
                        && (now - _historyReadAt >= HistoryRefreshInterval || signatureChanged))));
        if (!backgroundWarm && historyDue) _historyDeferredWhileHidden = false;

        var queueDue = detailsVisible
            ? (!backgroundWarm || !_queueReady || _snapshot.QueuedCount > 0 || _queueTotal > 0)
            : (backgroundWarm && !_queueReady);
        var queue = queueDue ? RefreshQueueAsync() : Task.CompletedTask;
        var history = forceHistory ? HistoryAsync(forceRefresh: true)
            : historyDue ? HistoryAsync(forceRefresh: _historyReadAt != default, backgroundWarm: backgroundWarm)
            : !backgroundWarm && detailsVisible && historyIdle && _historyReadAt != default && PageRows(_history) != _historyPageSize ? HistoryAsync()
            : Task.CompletedTask;

        await Task.WhenAll(queue, history);
        if (_openDataPending && generation == _generation)
        {
            _openDataPending = false;
            PerfTrace.Note($"router.panel.open-to-data {System.Diagnostics.Stopwatch.GetElapsedTime(_openDataStamp).TotalMilliseconds:0.00}ms");
        }
    }

    private async Task PageQueueAsync(int pages)
    {
        if (!_available || !_queueReady || _controlling) return;
        var offset = PageOffset(_queueOffset, pages, _queuePageSize, _queueTotal);
        if (offset == _queueOffset) return;
        _queueOffset = offset;
        await RefreshQueueAsync(userInitiated: true);
    }

    private async Task PageHistoryAsync(int pages)
    {
        if (!_available || _controlling) return;
        var offset = PageOffset(_historyOffset, pages, _historyPageSize, _historyTotal);
        if (offset == _historyOffset) return;
        _historyOffset = offset;
        await HistoryAsync();
    }

    private static int PageOffset(int offset, int pages, int size, int total) =>
        (int)Math.Clamp(offset + (long)pages * size, 0, Math.Max(0, (total - 1) / size * size));

    internal async Task RefreshQueueAsync(bool userInitiated = false)
    {
        if (_snapshot is null || _controlling || IsDisposed || (_queueLoading && !userInitiated)) return;
        var project = _snapshot.ProjectKey;
        var generation = _generation; var queueGeneration = ++_queueGeneration;
        _queueRequest?.Cancel(); _queueRequest?.Dispose();
        _queueRequest = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        var token = _queueRequest.Token;
        _queueLoading = true;
        if (_pinned && project != RouterMonitorClient.AllProjects) UpdateControls();
        try
        {
            EnsureDetailsLaidOut();
            _queuePageSize = PageRows(_queue);
            var page = await _client.QueueAsync(project, _queueOffset, token, _queuePageSize);
            if (generation != _generation || queueGeneration != _queueGeneration || IsDisposed) return;
            var items = RouterJson.Rows(page, "items").ToArray();
            if (RouterJson.Field(page, "items").ValueKind != JsonValueKind.Array || RouterJson.Number(page, "total") is not >= 0
                || items.Length > _queuePageSize) throw new InvalidDataException("Invalid queue page.");
            var selected = Selected(_queue);
            _applyingQueue = true; _queue.SuspendLayout();
            try
            {
                for (var i = 0; i < items.Length; i++)
                {
                    var row = items[i];
                    var displayed = _queue.Rows[i < _queue.RowCount ? i : _queue.Rows.Add()];
                    if (displayed.Tag is JsonElement previous && JsonElement.DeepEquals(previous, row)) continue;
                    var priority = RouterTaskPresentation.Priority(
                        RouterJson.Text(row, "queuePriority"), RouterJson.Text(row, "queuePriorityReason"));
                    displayed.SetValues(
                        RouterJson.Text(row, "task"),
                        priority.Label,
                        RouterTaskPresentation.Source(RouterJson.Text(row, "source")),
                        RouterJson.Text(row, "wait"));
                    displayed.Cells["priority"]!.Tag = priority.Tone;
                    displayed.Cells["priority"]!.ToolTipText = priority.ToolTip;
                    displayed.Cells["source"]!.ToolTipText = RouterJson.Text(row, "source");
                    displayed.Tag = row;
                    displayed.Selected = RouterJson.Text(row, "id") == selected;
                }
                while (_queue.RowCount > items.Length) _queue.Rows.RemoveAt(_queue.RowCount - 1);
            }
            finally { _queue.ResumeLayout(); _applyingQueue = false; }
            _queueOffset = RouterJson.Integer(page, "offset"); _queueTotal = RouterJson.Integer(page, "total");
            _queueReady = true;
            _queueHeading.Text = _queueTotal == 0 ? "排队" : $"排队  ·  {_queueTotal:N0}";
            if (_queue.EmptyTitle != "暂无排队任务")
            {
                _queue.EmptyTitle = "暂无排队任务";
                _queue.Invalidate();
            }
            SetEmptyTopTable(_detailsPage, _queue, _queueTotal == 0);
            _queuePage.Text = PageLabel(_queueOffset, _queueTotal, _queuePageSize);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { }
        catch (Exception e) when (Expected(e))
        {
            if (!IsDisposed && generation == _generation && queueGeneration == _queueGeneration)
            {
                var code = RecordReadFailure("queue", project, e);
                _queueReady = false;
                _queueHeading.Text = code == "timeout" ? "排队 · 超时" : "排队 · 暂不可用";
                _queue.EmptyTitle = "等待重新读取";
                _queue.Invalidate();
            }
        }
        finally { if (queueGeneration == _queueGeneration) { _queueLoading = false; if (!IsDisposed) UpdateControls(); } }
    }

    internal async Task HistoryAsync(bool forceRefresh = false, bool backgroundWarm = false)
    {
        if (_snapshot is not { } snapshot || _controlling || IsDisposed) return;
        var project = snapshot.ProjectKey;
        var generation = _generation;
        var historyGeneration = ++_historyGeneration;
        var today = DateOnly.FromDateTime(DateTime.Now);
        var kind = Key(_kind); var outcome = Key(_outcome); var day = EffectiveHistoryDay(today); var query = _query.Text;
        var key = JsonSerializer.Serialize(new[] { _snapshot.InstanceId, project, kind, outcome, day, query });
        var daysScopeKey = $"{_snapshot.InstanceId}|{project}|{kind}|{outcome}|{query}";
        var offset = _historyOffset;
        try
        {
            EnsureDetailsLaidOut();
            _historyPageSize = PageRows(_history);
            if (forceRefresh || !_historyBuffer.TryRead(key, offset, _historyPageSize, out _))
            {
                if (!forceRefresh && _historyDaysByScope.TryGetValue(daysScopeKey, out var cachedDays) && cachedDays.ValueKind == JsonValueKind.Array)
                {
                    var previewThroughput = RouterTaskPresentation.SummarizeDailyThroughput(cachedDays.EnumerateArray(), today, day);
                    var previewTip = previewThroughput.TooltipSection;
                    if (previewThroughput.HasDurations)
                    {
                        var previewDetails = RouterTaskPresentation.PreviewHistoryDetails(
                            project == RouterMonitorClient.AllProjects,
                            previewThroughput.ZeroEditorScriptCount,
                            _historyMetrics.Data.SlotDetails?.CanFilterWithoutCli == true);
                        previewThroughput = previewThroughput with { SlotDetails = previewDetails };
                        previewTip = previewTip.Length > 0
                            ? previewDetails.ParallelTooltip + Environment.NewLine + Environment.NewLine + previewTip
                            : previewDetails.ParallelTooltip;
                    }
                    ApplyHistoryMetrics(previewThroughput, previewTip);
                    Choice? previewDayChoice = null;
                    foreach (var item in _day.Items)
                        if (item is Choice choice && choice.Key == day) { previewDayChoice = choice; break; }
                    if (previewDayChoice is not null && !Equals(_day.SelectedItem, previewDayChoice)) _day.SelectedItem = previewDayChoice;
                }
                if (!forceRefresh || _historySummary.Text.Length == 0) _historySummary.Text = "正在读取…";

                if (_historyLoad is null || _historyLoad.IsCompleted || _historyLoadKey != key
                    || offset < _historyLoadOffset || offset + _historyPageSize > _historyLoadOffset + _historyLoadLimit)
                {
                    if (!forceRefresh && offset == 0 && _prefetchLoad is { IsCompleted: false } prefetch && _prefetchKey == key)
                    {
                        _historyRequest?.Cancel(); _historyRequest?.Dispose();
                        _historyRequest = _prefetchRequest;
                        _prefetchRequest = null;
                        _historyLoad = prefetch;
                        _prefetchLoad = null;
                        _historyLoadKey = key; _historyLoadOffset = 0;
                        _historyLoadLimit = RouterHistoryBuffer.Capacity;
                        _prefetchKey = "";
                        _historyAttemptAt = DateTimeOffset.UtcNow;
                    }
                    else
                    {
                        CancelPrefetch();
                        _historyRequest?.Cancel(); _historyRequest?.Dispose();
                        _historyRequest = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
                        _historyLoadKey = key; _historyLoadOffset = offset;
                        _historyLoadLimit = backgroundWarm && project == RouterMonitorClient.AllProjects
                            ? Math.Max(MaxPageRows, 2 * _historyPageSize) : RouterHistoryBuffer.Capacity;
                        _historyAttemptAt = DateTimeOffset.UtcNow;
                        _historyLoad = _client.HistoryAsync(project, kind, outcome, day, query, offset, _historyRequest.Token, _historyLoadLimit);
                    }
                }
                var page = await _historyLoad;
                if (generation != _generation || historyGeneration != _historyGeneration || IsDisposed) return;
                _historyBuffer.Store(key, page, _historyLoadLimit);
                _historySignature = ComputeHistorySignature(snapshot);
                _historySignatures[key] = _historySignature;
                offset = Math.Max(RouterJson.Integer(page, "offset"), Math.Min(offset, RouterJson.Integer(page, "total")));
            }
            if (generation != _generation || historyGeneration != _historyGeneration || IsDisposed) return;
            if (!_historyBuffer.TryRead(key, offset, _historyPageSize, out var slice) || slice is null)
                throw new InvalidDataException("History window does not cover the requested page.");
            if (_historySignatures.TryGetValue(key, out var cachedSignature)) _historySignature = cachedSignature;
            var selectedHistory = Selected(_history);
            var metadata = slice.Metadata; var total = slice.Total; _historyOffset = slice.Offset;
            _historyTotal = total;
            if (metadata.ValueKind == JsonValueKind.Object && metadata.TryGetProperty("days", out var daysElement) && daysElement.ValueKind == JsonValueKind.Array)
                _historyDaysByScope[daysScopeKey] = daysElement;
            var dayChoices = new List<(string Key, string Text)> { ("all", "全部日期") };
            var seenDays = new HashSet<string>(StringComparer.Ordinal);
            foreach (var d in RouterJson.Rows(metadata, "days"))
            {
                var dateKey = RouterJson.Text(d, "date");
                if (dateKey.Length == 0) continue;
                seenDays.Add(dateKey);
                dayChoices.Add((dateKey, RouterTaskPresentation.DayOptionLabel(d)));
            }
            if (day != "all" && !seenDays.Contains(day))
            {
                dayChoices.Insert(1, (day, $"{day} ({total:N0})"));
            }
            dayChoices.Add((PickDateKey, "指定日期…"));
            SyncChoices(_day, dayChoices, day);
            var counts = RouterJson.Field(metadata, "counts");
            var failed = RouterJson.Integer(counts, "failed");
            var groupLines = string.Join(Environment.NewLine, RouterJson.Rows(metadata, "groups").Where(g => RouterJson.Integer(g, "count") > 0)
                .Select(FormatGroupStats));
            var statistics = counts.ValueKind == JsonValueKind.Object
                ? $"结果合计：成功 {RouterJson.Integer(counts, "completed")} · 失败 {failed} · 取消 {RouterJson.Integer(counts, "cancelled")}"
                : "Router 未提供结果分项统计";
            if (groupLines.Length > 0) statistics += Environment.NewLine + groupLines;
            _historySummary.Text = outcome != "failed" && failed > 0 ? $"{total:N0} 条  ·  {failed:N0} 失败" : $"{total:N0} 条";
            var throughput = RouterTaskPresentation.SummarizeDailyThroughput(
                RouterJson.Rows(metadata, "days"),
                today,
                day);
            if (throughput.HasDurations)
            {
                var details = RouterTaskPresentation.HistoryDetails(metadata, project == RouterMonitorClient.AllProjects, throughput.ZeroEditorScriptCount);
                throughput = throughput with { SlotDetails = details };
                statistics += Environment.NewLine + Environment.NewLine + details.ParallelTooltip;
            }
            _historyReadAt = slice.CapturedAt;
            statistics = "记录快照 " + _historyReadAt.ToLocalTime().ToString("HH:mm:ss") + Environment.NewLine + statistics;
            if (throughput.TooltipSection.Length > 0)
                statistics += Environment.NewLine + Environment.NewLine + throughput.TooltipSection;

            _committedHistoryMetrics = throughput;
            _committedHistoryMetricsTooltip = statistics;
            ApplyHistoryMetrics(throughput, statistics);
            var finalPageSize = PageRows(_history);
            if (finalPageSize != _historyPageSize && _historyBuffer.TryRead(key, _historyOffset, finalPageSize, out var resizedSlice) && resizedSlice is not null)
            {
                _historyPageSize = finalPageSize;
                _historyOffset = resizedSlice.Offset;
                slice = resizedSlice;
            }
            PopulateHistoryRows(slice.Items, selectedHistory);

            // Feed fallback recent items for Tab 1 when Verify overview has no recent records.
            if (offset == 0 && slice.Items.Count > 0)
            {
                _recentFallbackItems = slice.Items.Take(5).Select(ToFallbackRecentItem).ToArray();
                if (!_verifyBoard.Model.Available || _verifyBoard.Model.RecentSubmissions.Count == 0)
                    _recentFeed.Update(_recentFallbackItems, "近期记录");
            }

            _historyPage.Text = PageLabel(_historyOffset, total, _historyPageSize);
            _history.EmptyTitle = _historyScope == RouterHistoryRangeKind.Today && kind == "all" && outcome == "finished" && string.IsNullOrWhiteSpace(query)
                ? "今日暂无已结束记录"
                : "没有匹配的记录";
            _history.Invalidate();
            _tips.SetToolTip(_historySummary, statistics); _historySummary.AccessibleDescription = statistics;
            UpdateControls();
            StartSiblingPrefetch(snapshot, project, kind, outcome, day, query, offset, today, daysScopeKey, generation);
        }
        catch (OperationCanceledException) when (_stop.IsCancellationRequested || generation != _generation || historyGeneration != _historyGeneration) { }
        catch (Exception e) when (Expected(e))
        {
            if (!IsDisposed && generation == _generation && historyGeneration == _historyGeneration)
            {
                var code = RecordReadFailure("history", project, e);
                _historySummary.Text = code == "timeout" ? "读取超时" : "暂不可用";
                if (_history.RowCount > 0)
                {
                    _historySummary.Text += " · 上次记录";
                    if (_committedHistoryMetrics is { } committed)
                        ApplyHistoryMetrics(committed, _committedHistoryMetricsTooltip);
                }
                else ClearHistoryMetrics();
                _history.EmptyTitle = "等待重新读取";
                _history.Invalidate();
            }
        }
    }

    private static RouterRecentItem ToFallbackRecentItem(JsonElement row)
    {
        var outcome = RouterJson.Text(row, "outcome");
        var isOk = outcome == "completed";
        var isCancelled = outcome == "cancelled";
        var icon = isOk ? "✓" : isCancelled ? "–" : "✗";
        var accent = isOk ? UiTokens.Positive : isCancelled ? UiTokens.Muted : UiTokens.Negative;
        var title = RouterJson.HistoryTask(row);
        var result = ResultName(row);
        var proj = RouterJson.Text(row, "projectName");
        var slotTag = proj.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase)
            ? RouterVerifyOverviewModel.ShortSlotName(proj)
            : RouterTaskPresentation.ProjectCaption(proj);
        var dur = RouterTaskPresentation.FormatCellDuration(RouterJson.Number(row, "occupiedSeconds") ?? RouterJson.Number(row, "executionSeconds"));
        var tip = JoinDetails(
            $"{icon} {title}",
            $"结果：{result}  ·  提交 {SubmittedTime(RouterJson.HistoryCreatedLocal(row))}",
            TimingDetails(row, includeSectionHeaders: false));
        return new(RouterJson.Text(row, "id"), title, icon, accent, result, accent, slotTag, dur, tip);
    }

    private int EffectiveMetricsLogicalHeight() =>
        _filtersVisible && IsCompactMetricsViewport() ? 0 : _historyMetrics.DesiredLogicalHeight;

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
        SyncHistoryMetricsLayout();
    }

    private void StartSiblingPrefetch(RouterSnapshot snapshot, string project, string kind, string outcome, string day, string query, int offset, DateOnly today, string daysScopeKey, int generation)
    {
        if (!_observe || !Visible || IsDisposed || _controlling || offset != 0 || kind != "all" || outcome != "finished" || !string.IsNullOrEmpty(query)) return;
        var todayKey = today.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        if (day != "all" && day != todayKey) return;
        var siblingDay = day == "all" ? todayKey : "all";
        var siblingKey = JsonSerializer.Serialize(new[] { snapshot.InstanceId, project, kind, outcome, siblingDay, query });
        if (_historyBuffer.TryRead(siblingKey, 0, Math.Max(1, _historyPageSize), out _)) return;
        if (_prefetchLoad is { IsCompleted: false } && _prefetchKey == siblingKey) return;

        CancelPrefetch();
        var cts = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        var load = _client.HistoryAsync(project, kind, outcome, siblingDay, query, 0, cts.Token, RouterHistoryBuffer.Capacity);
        _prefetchRequest = cts;
        _prefetchLoad = load;
        _prefetchKey = siblingKey;
        _ = CompletePrefetchAsync(load, cts, snapshot, siblingKey, daysScopeKey, generation);
    }

    private async Task CompletePrefetchAsync(Task<JsonElement> load, CancellationTokenSource cts, RouterSnapshot snapshot, string siblingKey, string daysScopeKey, int generation)
    {
        try
        {
            var page = await load;
            if (!IsDisposed && generation == _generation && ReferenceEquals(_prefetchLoad, load))
            {
                _historyBuffer.Store(siblingKey, page);
                _historySignatures[siblingKey] = ComputeHistorySignature(snapshot);
                if (page.ValueKind == JsonValueKind.Object && page.TryGetProperty("days", out var daysEl) && daysEl.ValueKind == JsonValueKind.Array)
                    _historyDaysByScope[daysScopeKey] = daysEl;
            }
        }
        catch (OperationCanceledException) { }
        catch (Exception e) when (Expected(e)) { }
        finally
        {
            if (ReferenceEquals(_prefetchLoad, load))
            {
                _prefetchLoad = null;
                _prefetchKey = "";
            }
            if (ReferenceEquals(_prefetchRequest, cts))
            {
                _prefetchRequest = null;
                cts.Dispose();
            }
        }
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

    private async Task PrimaryControlAsync(string action)
    {
        if (_snapshot is null || !RouterJson.IsHex(_primaryProjectKey, 64) || _primaryView.ValueKind != JsonValueKind.Object) return;
        var primaryRecovery = RouterJson.Field(RouterJson.Field(_primaryView, "resourceRecovery"), "primary");
        var targetSnapshot = _snapshot with { ProjectKey = _primaryProjectKey, View = _primaryView };
        await ControlAsync(targetSnapshot, RouterJson.Text(_primaryView, "requestId"),
            action == "stop" ? RouterJson.Text(primaryRecovery, "action") : action,
            nativeStop: action == "stop" ? RouterJson.Text(primaryRecovery, "nativeStop", "") : null);
    }

    private async Task CurrentControlAsync(string action)
    {
        if (_snapshot is null) return;
        var primary = RouterJson.Field(RouterJson.Field(_snapshot.View, "resourceRecovery"), "primary");
        await ControlAsync(_snapshot, RouterJson.Text(_snapshot.View, "requestId"),
            action == "stop" ? RouterJson.Text(primary, "action") : action,
            nativeStop: action == "stop" ? RouterJson.Text(primary, "nativeStop", "") : null);
    }

    private Task QueueControlAsync(string action, int? direction)
    {
        if (_snapshot is null || !_queueReady || _queue.SelectedRows.Count == 0 || _queue.SelectedRows[0].Tag is not JsonElement row) return Task.CompletedTask;
        var rank = RouterJson.Integer(row, "rank");
        return ControlAsync(_snapshot, RouterJson.Text(row, "id"), action, RouterJson.Text(row, "version"),
            direction == 1 ? 1 : direction == -1 ? rank - 1 : direction == 0 ? rank + 1 : null, queuedOnly: action == "cancel");
    }

    private async Task ControlAsync(RouterSnapshot snapshot, string requestId, string action, string? version = null, int? position = null, string? nativeStop = null, bool queuedOnly = false)
    {
        if (!_available || _controlling || !snapshot.IsFresh(DateTimeOffset.UtcNow)) return;
        if (action != "move" && action != "release")
        {
            _modal = true;
            try
            {
                if (MessageBox.Show(this, "只处理所选原请求；停止或取消回执不等于资源已释放。\n" + requestId,
                    "确认操作", MessageBoxButtons.OKCancel, MessageBoxIcon.Warning) != DialogResult.OK) return;
            }
            finally { _modal = false; }
        }
        _controlling = true; UpdateControls();
        try
        {
            var result = await _client.ControlAsync(snapshot, requestId, action, version, position,
                string.IsNullOrEmpty(nativeStop) ? null : nativeStop, queuedOnly, _stop.Token);
            if (!IsDisposed) _notice.Text = RouterJson.Text(result, "notice");
        }
        catch (Exception e) when (Expected(e)) { if (!IsDisposed) _notice.Text = e.Message + " 请刷新原请求，不会自动重试。"; }
        finally { _controlling = false; if (!IsDisposed) { UpdateControls(); await RefreshViewAsync(); } }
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
        var primaryControllable = snapshotFresh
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
    private static bool Expected(Exception e) => e is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException or InvalidOperationException or RouterCompatibilityException;

    private string RecordReadFailure(string operation, string project, Exception error)
    {
        var code = AppDiagnostics.MonitorFailureCode(error);
        if (_recordReadFailures)
            AppDiagnostics.RecordMonitorFailure("router", operation, project, code,
                error is HttpRequestException { StatusCode: { } status } ? (int)status : error is RouterMonitorHttpException monitor ? (int)monitor.HttpStatus : null);
        return code;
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
