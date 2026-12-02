namespace ZGSTokenBar.App;

internal sealed partial class IntakeObserverForm
{
    private IntakeItemsView _itemsView;
    private readonly Dictionary<IntakeItemsView, RouterButton> _viewButtons = [];
    private readonly RouterButton _triageNewer = new() { Visible = false }, _triageOlder = new() { Visible = false };
    private int _triageOffset;
    private int? _triageNextOffset;
    private bool ShowingTriageRecords => _itemsView == IntakeItemsView.History;
    internal int TriageRecordCount => ShowingTriageRecords ? _recent.RowCount : 0;

    private Control CreateViews()
    {
        var row = Flow(); row.AutoSize = true; row.Dock = DockStyle.None;
        foreach (var view in Enum.GetValues<IntakeItemsView>())
        {
            var button = new RouterButton { Text = ViewTitle(view), Selected = view == _itemsView,
                AccessibleName = T("工单视图 ", "Work item view ") + ViewTitle(view) };
            button.Click += async (_, _) =>
            {
                if (!_pinned) RequestPinChange(true);
                await SetItemsViewAsync(view);
            };
            _viewButtons.Add(view, button); row.Controls.Add(button);
        }
        return row;
    }

    internal Task SetItemsViewAsync(IntakeItemsView view)
    {
        if (!Enum.IsDefined(view)) throw new ArgumentOutOfRangeException(nameof(view));
        if (_itemsView == view) return Task.CompletedTask;
        _itemsView = view;
        _blocked.Visible = view != IntakeItemsView.Overview;
        _triageNewer.Visible = _triageOlder.Visible = ShowingTriageRecords;
        _recent.Columns[2].HeaderText = ShowingTriageRecords ? T("分拣结果", "Triage result") : T("当前状态", "State");
        _recent.Columns[3].HeaderText = ShowingTriageRecords ? T("工单更新", "Item updated") : T("更新", "Updated");
        _recent.AccessibleName = ShowingTriageRecords ? T("分拣记录", "Triage records") : T("近期工单", "Recent work items");
        ResetProjectSummary();
        foreach (var entry in _viewButtons) entry.Value.Selected = entry.Key == view;
        _recent.Rows.Clear(); ClearItem();
        return LoadRecentAsync();
    }

    private string ViewTitle(IntakeItemsView view) => view switch
    {
        IntakeItemsView.Overview => T("概览", "Overview"),
        IntakeItemsView.Triage => T("待分拣", "Triage"),
        IntakeItemsView.Pending => T("待执行", "Pending"),
        IntakeItemsView.Running => T("运行中", "Running"),
        IntakeItemsView.History => T("分拣记录", "History"),
        _ => T("近期", "Recent"),
    };
    private string ViewEmptyTitle() => _itemsView switch
    {
        IntakeItemsView.Overview => T("概览中没有工单", "No items in the overview"),
        IntakeItemsView.Triage => T("当前没有待分拣工单", "No items awaiting triage"),
        IntakeItemsView.Pending => T("当前没有待执行工单", "No items awaiting execution"),
        IntakeItemsView.Running => T("当前没有运行中工单", "No running items"),
        IntakeItemsView.History => T("本批工单没有分拣记录", "No triage records in these work items"),
        _ => T("没有匹配的近期工单", "No matching recent work items"),
    };

    private async Task<IReadOnlyList<IntakeItem>> ReadVisibleRowsAsync(IntakeAccess access, CancellationToken token)
    {
        if (ShowingTriageRecords)
        {
            _triageNextOffset = null;
            var page = await _client.TriageRecordsAsync(access, _projectKey, _blocked.Checked, _triageOffset, token);
            token.ThrowIfCancellationRequested();
            _triageNextOffset = page.NextOffset;
            return page.Records;
        }
        if (_itemsView != IntakeItemsView.Overview)
            return await _client.ItemsAsync(access, _projectKey, _itemsView, _blocked.Checked, token);
        var project = _projectKey;
        IntakeGatewayOverview overview;
        try
        {
            overview = project is null && _readGlobalOverview is not null
                ? await _readGlobalOverview(access, token)
                : await _client.OverviewAsync(project, token);
        }
        catch (IntakeReadException error) when (error.Code == "not_found")
        {
            token.ThrowIfCancellationRequested();
            _projectSummary.Text = T("旧版网关 · 近期工单", "Legacy gateway · Recent items");
            return await _client.RecentAsync(access, project, false, token);
        }
        token.ThrowIfCancellationRequested();
        if (overview.Revision != access.Revision) throw new IntakeReadException("account_changed");
        var nodes = overview.VisibleNodes == 0 ? T("无可见节点", "No visible nodes")
            : T($"节点就绪 {overview.ReadyNodes}/{overview.VisibleNodes}", $"Nodes ready {overview.ReadyNodes}/{overview.VisibleNodes}");
        _projectSummary.Text = T($"处理中 {overview.Summary.ProcessingCount}", $"Processing {overview.Summary.ProcessingCount}") + " · " + nodes;
        return overview.Items.Where(item => (project is null || project == item.Project)
            && access.Projects.Any(allowed => allowed.Key == item.Project)).ToArray();
    }

    private Control CreateStatusRow()
    {
        _triageNewer.Text = T("较新", "Newer");
        _triageNewer.AccessibleName = T("较新一批工单", "Newer work items");
        _triageNewer.Click += async (_, _) =>
            await LoadRecentAsync(Math.Max(0, _triageOffset - IntakeObserverClient.TriagePageSize));
        _triageOlder.Text = T("更早", "Older");
        _triageOlder.AccessibleName = T("更早一批工单", "Older work items");
        _triageOlder.Click += async (_, _) =>
        {
            if (_triageNextOffset is { } next) await LoadRecentAsync(next);
        };
        return CreateHeader(_status, Flow(_triageNewer, _triageOlder), 148);
    }

    private string TriageResult(IntakeTriageRecord record) => record.Result switch
    {
        "auto_execute" => T("决定自动执行", "Auto-execute"),
        "screened_no_action" => T("无需执行", "No action needed"),
        "human_required" => T("需人工处理", "Human review"),
        "canceled" => T("已取消分拣", "Triage canceled"),
        "archived" => T("预检已归档", "Precheck archived"),
        _ => T("原卡有记录", "Recorded on item"),
    };

    private void SetRecentEmpty(string title, string detail)
    {
        _recent.EmptyTitle = title; _recent.EmptyDetail = detail; _recent.Invalidate();
    }
    private void SetTimelineEmpty(string? title = null, string? detail = null)
    {
        _timeline.EmptyTitle = title ?? T("尚未选择工单", "No work item selected");
        _timeline.EmptyDetail = detail ?? T("单击上方工单后查看时间线", "Select an item above to view its timeline");
        _timeline.Invalidate();
    }
}
