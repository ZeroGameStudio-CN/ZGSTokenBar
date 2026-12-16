using System.Text.Json;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed partial class RouterMonitorForm
{
    private RouterSurface _primarySection = null!;
    private RouterSurface _verifySection = null!;
    private readonly Label _primaryHeading = Label("当前", 35);
    private RouterButton _primaryProjectTag = null!;
    private readonly RouterStatusBadge _primaryHeadline = new() { Text = "读取中", Margin = Padding.Empty };
    private Button _overviewMenuButton = null!;
    private readonly ContextMenuStrip _overviewMenu = new() { ShowImageMargin = false };
    private ToolStripMenuItem _overviewStop = null!, _overviewCancel = null!, _overviewRelease = null!;
    private TableLayoutPanel _primarySingle = null!;
    private readonly Label _primaryTask = Label("", 560);
    private readonly Label _primaryElapsed = Label("", 130);
    private readonly Label _primaryDetail = Label("", 206);
    private readonly Label _primaryAlert = Label("", 720);
    private readonly RouterGrid _active = Grid();
    private readonly RouterVerifyBoard _verifyBoard = new() { Dock = DockStyle.Fill };
    private string _primaryProjectKey = "", _primaryProjectName = "";
    private JsonElement _primaryView;
    private int _primaryLogicalHeight = 102;
    private void BuildWorkspaceSections()
    {
        // Section A: Primary Workspace card
        _primaryProjectTag = Button("", async () =>
        {
            if (_primaryProjectKey.Length > 0) await ToggleProjectAsync(_primaryProjectKey);
        });
        _primaryProjectTag.AccessibleName = "筛选主工作区";
        _primaryProjectTag.Kind = RouterButtonKind.Link;
        _primaryHeading.Height = _primaryDetail.Height = _primaryProjectTag.Height = 25;
        _primaryProjectTag.AutoSize = true;
        _primaryProjectTag.MaximumSize = new Size(108, 0);
        _primaryHeading.Margin = Padding.Empty;
        _primaryProjectTag.Margin = Padding.Empty;
        _more.Margin = new Padding(2, 0, 5, 0);
        _primaryElapsed.TextAlign = ContentAlignment.MiddleRight;
        _primaryTask.Dock = _primaryElapsed.Dock = _primaryAlert.Dock = DockStyle.Fill;
        _primaryTask.Margin = _primaryElapsed.Margin = _primaryAlert.Margin = Padding.Empty;
        _primaryDetail.Margin = new Padding(8, 0, 0, 0);

        _overviewMenuButton = IconButton(RouterButtonIcon.More, "主工作区操作", () =>
        {
            if (!Switching) _overviewMenu.Show(_overviewMenuButton, new Point(0, _overviewMenuButton.Height));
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
        _active.CellClick += async (_, e) =>
        {
            if (e.RowIndex >= 0 && e.ColumnIndex == 0 && _active.Rows[e.RowIndex].Cells[0].Tag is string key)
                await ToggleProjectAsync(key);
        };
        var activePager = new MonitorTablePager(_active, hideSinglePage: true);

        var primaryActions = Flow([_overviewMenuButton, .. activePager.Buttons.Reverse()]);
        primaryActions.FlowDirection = FlowDirection.RightToLeft;

        var primaryLayout = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        primaryLayout.ColumnStyles.Add(new(SizeType.Percent, 100));
        primaryLayout.RowStyles.Add(new(SizeType.Absolute, 26));
        primaryLayout.RowStyles.Add(new(SizeType.Percent, 100));
        var projectBar = _sharedWorkspace
            ? Flow(_primaryHeading, _allProjects, _primaryProjectTag, _more, _primaryHeadline, _primaryDetail)
            : Flow(_primaryHeading, _primaryProjectTag, _primaryHeadline, _primaryDetail);
        primaryActions.AutoSize = true;
        primaryActions.Dock = DockStyle.None;
        primaryActions.Anchor = AnchorStyles.Right;
        var primaryHeader = Header(projectBar, primaryActions, 0);
        primaryHeader.ColumnStyles[1].SizeType = SizeType.AutoSize;
        primaryLayout.Controls.Add(primaryHeader, 0, 0);

        _primarySingle = new UiTable { Dock = DockStyle.Fill, Margin = Padding.Empty, ColumnCount = 1, RowCount = 2 };
        _primarySingle.ColumnStyles.Add(new(SizeType.Percent, 100));
        _primarySingle.RowStyles.Add(new(SizeType.Absolute, 24));
        _primarySingle.RowStyles.Add(new(SizeType.Absolute, 0));
        _primarySingle.Controls.Add(Header(_primaryTask, _primaryElapsed, 138), 0, 0);
        _primarySingle.Controls.Add(_primaryAlert, 0, 1);

        var primaryBody = new UiPanel { Dock = DockStyle.Fill, Margin = Padding.Empty };
        primaryBody.Controls.AddRange([_primarySingle, _active]);
        primaryLayout.Controls.Add(primaryBody, 0, 1);

        _primarySection = RouterSurface.Section("主工作区", featured: true);
        _primarySection.Controls.Add(primaryLayout);
        _body.Controls.Add(_primarySection, 0, 0);

        // The verification strip shares the same project selection as the workspace.
        _verifyBoard.PointerTooltipChanged += (_, _) => _tips.Set(_verifyBoard, _verifyBoard.PointerTooltip);
        _verifyBoard.InspectSlotQueueRequested += async (_, slot) => await InspectVerifySlotAsync(slot);
        _verifySection = RouterSurface.Section("验证提交池");
        _verifySection.Controls.Add(_verifyBoard);
        _body.Controls.Add(_verifySection, 0, 2);
    }

    internal async Task InspectVerifySlotAsync(RouterVerifySlotView slot)
    {
        if (IsDisposed || Disposing || _snapshot is null) return;
        var targetKey = ResolveProjectKey(_snapshot, slot.ProjectPath, slot.SlotId);
        if (targetKey.Length == 0)
        {
            if (!_pinned) RequestPinChange(true);
            _notice.Text = $"槽位 {slot.ShortLabel} 尚未注册项目队列。悬停可查看状态。";
            return;
        }
        await ToggleProjectAsync(targetKey);
    }

    private void PaintActiveStatus(object? sender, DataGridViewCellPaintingEventArgs e)
    {
        if (e.RowIndex >= 0 && e.ColumnIndex == 0 && e.Graphics is { } graphics)
        {
            var selected = Equals(_active.Rows[e.RowIndex].Cells[0].Tag, _project);
            var s = RouterVisualGeometry.Scale(_active);
            e.PaintBackground(e.ClipBounds, false);
            UiPaint.ActionSurface(graphics, RectangleF.Inflate(e.CellBounds, -2 * s, -2 * s),
                _active.BackgroundColor, s, _active.HoveredRow == e.RowIndex, selected, false, outlined: true);
            e.PaintContent(e.ClipBounds);
            e.Handled = true;
            return;
        }
        if (e.RowIndex < 0 || e.ColumnIndex != _active.Columns["state"]!.Index
            || _active.Rows[e.RowIndex].Tag is not Color accent) return;
        _active.PaintPill(e, accent);
    }

    private void ApplyOverviewSections(RouterSnapshot snapshot, bool fresh, RouterVerifyOverviewModel? parsed = null)
    {
        _verifyBoard.Update(parsed ?? RouterVerifyOverviewModel.Parse(fresh ? snapshot.VerifyOverview : null));
        var verifyModel = _verifyBoard.Model;

        // Primary Workspace card (filters out POB_Verify_* and all Verify slots, including offline standby)
        var allVerifySlots = verifyModel.AllSlots.Count > 0 ? verifyModel.AllSlots : verifyModel.Slots;
        var verifyPaths = new HashSet<string>(
            allVerifySlots.Select(s => NormalizePath(s.ProjectPath)).Where(p => p.Length > 0),
            StringComparer.OrdinalIgnoreCase);
        var verifyNames = new HashSet<string>(
            allVerifySlots.Select(s => s.SlotId),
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
        var primaryWaiting = snapshot.WaitingFor(primaryKey);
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
            return key != primaryKey && !activeByKey.ContainsKey(key) && snapshot.WaitingFor(key) > 0;
        }).ToArray();
        activeByKey.TryGetValue(primaryKey, out var primaryActive);
        JsonElement primaryView = primaryActive is not null
            ? primaryActive.View
            : (string.Equals(snapshot.ProjectKey, primaryKey, StringComparison.OrdinalIgnoreCase) ? snapshot.View : default);

        _primaryProjectKey = primaryKey;
        _primaryView = primaryView;
        _primaryProjectTag.Visible = primaryKey.Length > 0;
        _primaryProjectTag.Text = RouterTaskPresentation.ProjectCaption(primaryName);
        _primaryProjectName = primaryName;

        var showMulti = secondaryActive.Length > 0 || secondaryQueuedOnly.Length > 0;
        _active.Visible = showMulti;
        if (showMulti) _primarySingle.Visible = _primaryDetail.Visible = false;

        if (showMulti)
        {
            var rowsToDisplay = new List<(string Key, string Name, string Task, string TaskTip, string State, Color Tone, string Elapsed, string ElapsedTip, string StateTip)>();

            if (primaryActive is not null)
            {
                rowsToDisplay.Add(BuildActiveRow(primaryKey, primaryActive.Name, primaryActive.View, fresh));
            }
            else if (primaryRow.ValueKind == JsonValueKind.Object)
            {
                var idleState = fresh ? (primaryWaiting > 0 ? $"排队 {primaryWaiting}" : "空闲") : "状态未确认";
                var idleTone = fresh ? (primaryWaiting > 0 ? UiTokens.Accent : UiTokens.Muted) : UiTokens.Warning;
                rowsToDisplay.Add((primaryKey, primaryName, "当前无运行中任务", primaryName, idleState, idleTone, "—", "", idleState));
            }

            foreach (var sec in secondaryActive)
                rowsToDisplay.Add(BuildActiveRow(RouterJson.Text(sec.View, "projectKey"), sec.Name, sec.View, fresh));

            foreach (var qRow in secondaryQueuedOnly)
            {
                var qName = RouterJson.Text(qRow, "name");
                var qPend = snapshot.WaitingFor(RouterJson.Text(qRow, "key"));
                var qState = fresh ? $"排队 {qPend}" : "状态未确认";
                rowsToDisplay.Add((RouterJson.Text(qRow, "key"), qName, "等待调度", qName, qState, fresh ? UiTokens.Accent : UiTokens.Warning, "—", "", qState));
            }

            var hadSelection = _active.CurrentCell is not null;
            for (var i = 0; i < rowsToDisplay.Count; i++)
            {
                var item = rowsToDisplay[i];
                var row = _active.Rows[i < _active.RowCount ? i : _active.Rows.Add()];
                row.Tag = item.Tone;
                row.Cells[0].Tag = item.Key;
                RouterGrid.SetCell(row.Cells[0], RouterTaskPresentation.ProjectCaption(item.Name));
                RouterGrid.SetCell(row.Cells[1], item.Task, item.TaskTip);
                RouterGrid.SetCell(row.Cells[2], item.State, item.StateTip);
                RouterGrid.SetCell(row.Cells[3], item.Elapsed, item.ElapsedTip);
                row.Cells[3].Style.ForeColor = item.Elapsed is "—" or "用时 —" ? UiTokens.Muted : UiTokens.Info;
            }
            while (_active.RowCount > rowsToDisplay.Count) _active.Rows.RemoveAt(_active.RowCount - 1);
            if (!hadSelection) { _active.ClearSelection(); _active.CurrentCell = null; }

            var jobs = activeNonVerify.Count(p => RouterJson.IsHex(RouterJson.Text(p.View, "requestId"), 32));
            var windows = activeNonVerify.Length - jobs;
            var needsAttention = activeNonVerify.Any(p => RouterJson.Text(p.View, "tone") is "negative" or "failed" or "attention" or "danger");
            _primaryHeadline.Text = !fresh ? "状态未确认"
                : windows > 0 ? $"{jobs} 个任务 · {windows} 个窗口"
                : jobs > 0 ? $"{jobs} 项运行中" : "等待调度";
            _primaryHeadline.Accent = RouterVisualPalette.State(!fresh ? "warning" : needsAttention ? "negative" : jobs > 0 ? "running" : "waiting");
            _primaryLogicalHeight = Math.Clamp(54 + rowsToDisplay.Count * (int)UiTokens.RowHeight, 108, 158);
        }
        else
        {
            var hasView = primaryView.ValueKind == JsonValueKind.Object;
            var hasWindow = hasView && RouterMonitorClient.HasActiveEditorWindow(primaryView);
            var hasActiveReq = hasView && RouterJson.IsHex(RouterJson.Text(primaryView, "requestId"), 32);
            var isActive = hasActiveReq || hasWindow;
            var pTone = !fresh ? "warning"
                : hasView ? RouterJson.Text(primaryView, "tone", isActive ? "running" : "idle")
                : (primaryWaiting > 0 ? "waiting" : "idle");
            var pHeadline = !fresh ? "状态未确认"
                : hasView ? RouterJson.Text(primaryView, "headline", isActive ? "运行中" : "空闲")
                : primaryWaiting > 0 ? "等待调度"
                : verifyModel.Queued > 0 || verifyModel.Active > 0 || verifyModel.Blocked > 0 ? "主区空闲" : "空闲";
            _primaryHeadline.Text = pHeadline;
            _primaryHeadline.Accent = RouterVisualPalette.State(pTone);

            var heading = hasView ? RouterTaskPresentation.Heading(RouterJson.Text(primaryView, "task")) : new("", "", "");
            _primaryTask.Text = isActive && heading.Title.Length > 0
                ? heading.Title
                : (fresh ? "当前无运行中任务" : "等待重新同步主工作区状态");
            _primaryTask.ForeColor = isActive ? UiTokens.TextStrong : UiTokens.TextSecondary;
            _primaryTask.AccessibleDescription = heading.Original;

            _primaryElapsed.Text = isActive ? ElapsedText(primaryView, fresh) : "";
            var owner = hasView ? RouterJson.Text(RouterJson.Field(primaryView, "owner"), "label") : "";
            var progress = fresh && hasView ? RouterJson.Text(primaryView, "progressClock") : "";
            var observation = hasView ? Observation(primaryView) : "";
            var source = RouterTaskPresentation.Source(owner).Split(" · ", 2)[0];
            if (source == "verify-router") source = "验证池";
            var context = progress.Length > 0 ? progress : observation.Length == 0 ? heading.Context : "";
            _primaryDetail.Text = string.Join("  ·  ", new[] { source.Length > 0 ? "来源 " + source : "", context }
                .Where(part => !string.IsNullOrWhiteSpace(part)));
            _tips.Set(_primaryElapsed, progress);
            _primaryHeadline.AccessibleDescription = observation;
            _tips.Set(_primaryTask, heading.Original);
            _tips.Set(_primaryDetail, RouterTaskPresentation.Source(owner));

            var showAlert = fresh && (pTone is "warning" or "negative" or "failed" or "attention" || hasWindow) && observation.Length > 0;
            _primaryAlert.Visible = showAlert;
            _primaryAlert.Text = showAlert ? observation : "";
            _tips.Set(_primaryAlert, observation);
            _primaryAlert.ForeColor = pTone is "negative" or "failed" or "attention" ? UiTokens.Negative : UiTokens.Warning;
            _primarySingle.RowStyles[1].Height = showAlert ? 20 * _popoverScale : 0;
            _primarySingle.Visible = isActive || showAlert;
            _primaryLogicalHeight = showAlert ? 98 : isActive ? 78 : 56;
            _primaryDetail.Visible = _details && (isActive || showAlert);
        }

        SyncProjectSelection(snapshot);
        FitPanel();
    }

    private void SyncProjectSelection(RouterSnapshot snapshot)
    {
        _primaryProjectTag.Selected = _project == _primaryProjectKey;
        _primaryProjectTag.AccessibleDescription = _primaryProjectTag.Selected ? "取消筛选" : $"筛选 {_primaryProjectName}";
        foreach (DataGridViewRow row in _active.Rows)
        {
            var cell = row.Cells[0];
            var selected = Equals(cell.Tag, _project);
            var tip = selected ? "取消筛选" : $"筛选 {cell.Value}";
            if (cell.ToolTipText != tip)
            {
                cell.ToolTipText = tip;
                _active.InvalidateCell(cell);
            }
        }
        var slotId = _project == RouterMonitorClient.AllProjects ? null
            : _verifyBoard.Model.Slots.FirstOrDefault(slot => ResolveProjectKey(snapshot, slot.ProjectPath, slot.SlotId) == _project)?.SlotId;
        _verifyBoard.SelectedSlotId = slotId;
        SyncProjectPicker(snapshot);
    }

    private static (string Key, string Name, string Task, string TaskTip, string State, Color Tone, string Elapsed, string ElapsedTip, string StateTip) BuildActiveRow(
        string key, string name, JsonElement view, bool fresh)
    {
        var heading = RouterTaskPresentation.Heading(RouterJson.Text(view, "task"));
        var state = fresh ? RouterJson.Text(view, "headline", "状态未确认") : "状态未确认";
        var tone = RouterVisualPalette.State(fresh ? RouterJson.Text(view, "tone") : "warning");
        var elapsed = ElapsedText(view, fresh);
        var taskTip = JoinDetails(heading.Original, RouterJson.Text(RouterJson.Field(view, "owner"), "label"));
        var stateTip = JoinDetails(state, Observation(view));
        var elapsedTip = JoinDetails(elapsed, fresh ? RouterJson.Text(view, "progressClock") : "");
        return (key, name, heading.Title, taskTip, state, tone, elapsed, elapsedTip, stateTip);
    }
}
