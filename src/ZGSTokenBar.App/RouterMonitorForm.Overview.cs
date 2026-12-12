using System.Text.Json;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed partial class RouterMonitorForm
{
    // Tab 1: Overview (Primary Workspace + Verify Board + Recent Feed)
    private TableLayoutPanel _overviewPage = null!;
    private RouterSurface _primarySection = null!;
    private RouterSurface _verifySection = null!;
    private RouterSurface _recentSection = null!;
    private readonly Label _primaryHeading = Label("主工作区", 64);
    private readonly Label _primaryProjectTag = Label("", 120);
    private readonly RouterStatusBadge _primaryHeadline = new() { Text = "读取中", Margin = Padding.Empty };
    private RouterButton _primaryQueueBadge = null!;
    private Button _overviewMenuButton = null!;
    private readonly ContextMenuStrip _overviewMenu = new() { ShowImageMargin = false };
    private ToolStripMenuItem _overviewStop = null!, _overviewCancel = null!, _overviewRelease = null!;
    private TableLayoutPanel _primarySingle = null!;
    private readonly Label _primaryTask = Label("", 560);
    private readonly Label _primaryElapsed = Label("", 130);
    private readonly Label _primaryDetail = Label("", 720);
    private readonly Label _primaryAlert = Label("", 720);
    private readonly RouterGrid _active = Grid();
    private readonly RouterVerifyBoard _verifyBoard = new() { Dock = DockStyle.Fill };
    private readonly RouterRecentFeed _recentFeed = new() { Dock = DockStyle.Fill };
    private string HistorySource => _historyScope == RouterHistoryRangeKind.Today ? "全部项目 · 今日" : "全部项目";
    private string _primaryProjectKey = "";
    private JsonElement _primaryView;
    private int _primaryLogicalHeight = 102;
    private IReadOnlyList<RouterRecentItem> _recentFallbackItems = [];

    private void BuildOverviewPage()
    {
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

        _primaryQueueBadge = Button("本项目排队 0", async () =>
        {
            if (_primaryProjectKey.Length > 0)
                await SelectProjectAsync(_primaryProjectKey);
            else
                await SelectTabAsync(RouterMonitorTab.QueueAndHistory);
        });
        _primaryQueueBadge.AccessibleName = "查看主工作区排队";
        _primaryQueueBadge.Visible = false;
        _primaryQueueBadge.Margin = new Padding(0, 0, 4, 0);

        _overviewMenuButton = IconButton(RouterButtonIcon.More, "主工作区操作", () =>
        {
            _overviewMenu.Show(_overviewMenuButton, new Point(0, _overviewMenuButton.Height));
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
                FitPanel();
            }
        };
        _verifyBoard.InspectSlotQueueRequested += async (_, slot) =>
        {
            try { await InspectVerifySlotAsync(slot); } catch { }
        };
        _verifySection = RouterSurface.Section("验证提交池");
        _verifySection.Controls.Add(_verifyBoard);
        _overviewPage.Controls.Add(_verifySection, 0, 1);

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
            await OpenAllHistoryAsync();
        };
        _recentSection = RouterSurface.Section("近期动态");
        _recentSection.Margin = Padding.Empty;
        _recentSection.Controls.Add(_recentFeed);
        _overviewPage.Controls.Add(_recentSection, 0, 2);
    }

    private void SyncOverviewLayout(bool performLayout = true)
    {
        var primaryH = _primaryLogicalHeight * _popoverScale;
        var verifyOverhead = _verifySection.Margin.Vertical + _verifySection.Padding.Vertical + 2f;
        var desiredBoardH = (float)Math.Ceiling(_verifyBoard.DesiredLogicalHeight * _popoverScale + verifyOverhead);
        var availableH = Math.Max(0, _pageHost.ClientSize.Height);
        var boardH = desiredBoardH;
        if (availableH > 0)
        {
            // Protect recent results while fitting the verification grid and any open drawer.
            var recentOverhead = _recentSection.Margin.Vertical + _recentSection.Padding.Vertical + 2f;
            var minRecentH = Math.Min(
                availableH * 0.28f,
                recentOverhead + RouterRecentFeed.MinimumFeedLogicalHeight * _popoverScale);
            var minBoardH = Math.Min(
                desiredBoardH,
                _verifyBoard.ComputeMinimumHeight(_popoverScale) + verifyOverhead);
            var maxBoardWithDesiredPrimary = Math.Max(0f, availableH - primaryH - minRecentH);

            if (desiredBoardH <= maxBoardWithDesiredPrimary)
            {
                boardH = desiredBoardH;
            }
            else if (minBoardH <= maxBoardWithDesiredPrimary)
            {
                boardH = maxBoardWithDesiredPrimary;
            }
            else
            {
                // Multi-project primary card would starve the verify board (e.g. 4 primary projects on 1024x728 @ 1.5x):
                // compact _primarySection so MonitorTablePager pages cleanly while _verifySection keeps its full minimum height.
                var minPrimaryH = (_active.Visible ? 82f : 76f) * _popoverScale;
                var maxBoardAfterPrimaryCompact = Math.Max(0f, availableH - minPrimaryH - minRecentH);
                boardH = Math.Min(desiredBoardH, Math.Max(Math.Min(minBoardH, maxBoardAfterPrimaryCompact), maxBoardWithDesiredPrimary));
                primaryH = Math.Max(minPrimaryH, Math.Min(primaryH, availableH - boardH - minRecentH));
                if (primaryH + boardH + minRecentH > availableH)
                {
                    boardH = Math.Max(60f * _popoverScale, availableH - primaryH - minRecentH);
                }
            }
        }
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

    internal async Task InspectVerifySlotAsync(RouterVerifySlotView slot)
    {
        if (IsDisposed || Disposing || _snapshot is null) return;
        var targetKey = ResolveProjectKey(_snapshot, slot.ProjectPath, slot.SlotId);
        if (targetKey.Length == 0)
        {
            _notice.Text = $"{slot.SlotId} 暂无可切换的 Direct Core 队列记录。";
            return;
        }
        await SelectProjectAsync(targetKey);
    }

    private void PaintActiveStatus(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex < 0 || e.ColumnIndex != _active.Columns["state"]!.Index
            || _active.Rows[e.RowIndex].Tag is not Color accent) return;
        _active.PaintPill(e, accent);
    }

    private void ApplyOverviewSections(RouterSnapshot snapshot, bool fresh, RouterVerifyOverviewModel? parsed = null)
    {
        if (!fresh) _recentFallbackItems = [];
        _verifyBoard.Update(parsed ?? RouterVerifyOverviewModel.Parse(fresh ? snapshot.VerifyOverview : null));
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
            _recentFeed.Update(_recentFallbackItems, HistorySource);
        }
        else
        {
            _recentFeed.Update([], fresh ? HistorySource : "状态未确认");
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


        var primaryName = primaryRow.ValueKind == JsonValueKind.Object ? RouterJson.Text(primaryRow, "name") : "";
        var primaryKey = primaryRow.ValueKind == JsonValueKind.Object ? RouterJson.Text(primaryRow, "key") : "";
        // Catalog pending also includes running/blocked work. Use only the observed waiting count.
        var primaryWaiting = snapshot.ProjectQueueCounts.GetValueOrDefault(primaryKey);
        var activeByKey = new Dictionary<string, RouterActiveProject>(StringComparer.Ordinal);
        foreach (var act in snapshot.ActiveProjects)
        {
            var key = RouterJson.Text(act.View, "projectKey");
            if (key.Length > 0) activeByKey[key] = act;
        }
        var activeNonVerify = nonVerifyCatalog.Select(r => activeByKey.GetValueOrDefault(RouterJson.Text(r, "key")))
            .OfType<RouterActiveProject>().ToArray();
        var secondaryActive = activeNonVerify.Where(p => RouterJson.Text(p.View, "projectKey") != primaryKey).ToArray();
        var secondaryQueuedOnly = nonVerifyCatalog.Where(r =>
        {
            var key = RouterJson.Text(r, "key");
            return key != primaryKey && !activeByKey.ContainsKey(key) && snapshot.ProjectQueueCounts.GetValueOrDefault(key) > 0;
        }).ToArray();
        activeByKey.TryGetValue(primaryKey, out var primaryActive);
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

            if (primaryActive is not null)
            {
                rowsToDisplay.Add(BuildActiveRow(primaryActive.Name, primaryActive.View, fresh));
            }
            else if (primaryRow.ValueKind == JsonValueKind.Object)
            {
                var idleState = fresh ? (primaryWaiting > 0 ? $"排队 {primaryWaiting}" : "空闲") : "状态未确认";
                var idleTone = fresh ? (primaryWaiting > 0 ? UiTokens.Accent : UiTokens.Muted) : UiTokens.Warning;
                rowsToDisplay.Add((primaryName, "当前无运行中任务", primaryName, idleState, idleTone, "—", "", idleState));
            }

            foreach (var sec in secondaryActive)
                rowsToDisplay.Add(BuildActiveRow(sec.Name, sec.View, fresh));

            foreach (var qRow in secondaryQueuedOnly)
            {
                var qName = RouterJson.Text(qRow, "name");
                var qPend = snapshot.ProjectQueueCounts[RouterJson.Text(qRow, "key")];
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

            var jobs = activeNonVerify.Count(p => RouterJson.IsHex(RouterJson.Text(p.View, "requestId"), 32));
            var windows = activeNonVerify.Length - jobs;
            var needsAttention = activeNonVerify.Any(p => RouterJson.Text(p.View, "tone") is "negative" or "failed" or "attention" or "danger");
            _primaryProjectTag.Text = "";
            _primaryHeadline.Text = !fresh ? "状态未确认"
                : windows > 0 ? $"{jobs} 个任务 · {windows} 个窗口"
                : jobs > 0 ? $"{jobs} 项运行中" : "等待调度";
            _primaryHeadline.Accent = RouterVisualPalette.State(!fresh ? "warning" : needsAttention ? "negative" : jobs > 0 ? "running" : "waiting");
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
                : (primaryWaiting > 0 ? "waiting" : "idle");
            var pHeadline = !fresh ? "状态未确认"
                : hasView ? RouterJson.Text(primaryView, "headline", isActive ? "运行中" : "空闲")
                : (primaryWaiting > 0 ? "等待调度" : "空闲");
            _primaryHeadline.Text = pHeadline;
            _primaryHeadline.Accent = RouterVisualPalette.State(pTone);
            _primaryHeadline.Invalidate();

            var pQueued = hasView ? RouterJson.Integer(primaryView, "queuedCount") : primaryWaiting;
            _primaryQueueBadge.Visible = fresh && pQueued > 0;
            if (_primaryQueueBadge.Visible) _primaryQueueBadge.Text = $"本项目排队 {pQueued}";

            var heading = hasView ? RouterTaskPresentation.Heading(RouterJson.Text(primaryView, "task")) : new("", "", "");
            _primaryTask.Text = isActive && heading.Title.Length > 0
                ? heading.Title
                : (fresh ? "当前无运行中任务" : "等待重新同步主工作区状态");
            _primaryTask.ForeColor = isActive ? UiTokens.TextStrong : UiTokens.TextSecondary;
            SetTip(_primaryTask, heading.Original);
            _primaryTask.AccessibleDescription = heading.Original;

            _primaryElapsed.Text = isActive ? ElapsedText(primaryView, fresh) : "";
            var owner = hasView ? RouterJson.Text(RouterJson.Field(primaryView, "owner"), "label") : "";
            var progress = fresh && hasView ? RouterJson.Text(primaryView, "progressClock") : "";
            var observation = hasView ? Observation(primaryView) : "";
            var detailParts = new List<string>(3);
            if (!string.IsNullOrWhiteSpace(progress)) detailParts.Add(progress);
            if (!string.IsNullOrWhiteSpace(heading.Context) && observation.Length == 0) detailParts.Add(heading.Context);
            if (!string.IsNullOrWhiteSpace(owner))
            {
                var source = RouterTaskPresentation.Source(owner).Split(" · ", 2)[0];
                detailParts.Add("来源 " + (source.Length > 30 ? source[..30] + "…" : source));
            }
            _primaryDetail.Text = string.Join("  ·  ", detailParts);
            SetTip(_primaryDetail, JoinDetails(owner, heading.Context, progress, observation));

            var showAlert = fresh && (pTone is "warning" or "negative" or "failed" or "attention" || hasWindow) && observation.Length > 0;
            _primaryAlert.Visible = showAlert;
            _primaryAlert.Text = showAlert ? "⚠ " + observation : "";
            _primaryAlert.ForeColor = pTone is "negative" or "failed" or "attention" ? UiTokens.Negative : UiTokens.Warning;
            _primarySingle.RowStyles[2].Height = showAlert ? 20 * _popoverScale : 0;
            _primarySingle.Visible = isActive || showAlert;
            _primaryLogicalHeight = showAlert ? 118 : isActive ? 98 : 56;
        }

        SyncOverviewLayout();
        FitPanel();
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
        if (proj.Length > 0 && title.StartsWith(proj + " · ", StringComparison.Ordinal)) title = title[(proj.Length + 3)..];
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
}
