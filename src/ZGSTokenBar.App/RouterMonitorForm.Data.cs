using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed partial class RouterMonitorForm
{
    private RouterSnapshot? _snapshot;
    private bool _refreshing, _refreshHistoryRequested, _controlling, _available, _syncingProjectPicker;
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

    internal void ApplySnapshot(RouterSnapshot snapshot)
    {
        if (_snapshot is { } previous && previous.InstanceId != snapshot.InstanceId) ResetPages(clearHistoryCache: true);
        _snapshot = snapshot;
        _project = snapshot.ProjectKey;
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
        var scope = snapshot.ProjectKey == RouterMonitorClient.AllProjects ? "全部排队" : "本项目排队";
        var nextBadge = tabQueued > 0 ? $"{scope} {tabQueued}" : "";
        if (_tabDetails.BadgeText != nextBadge)
        {
            _tabDetails.BadgeText = nextBadge;
            _tabStrip.PerformLayout();
            _tabStrip.Parent?.PerformLayout();
        }

        ApplyDetailsCurrentTask(snapshot, fresh);
        if (snapshot.ProjectKey == RouterMonitorClient.AllProjects)
        {
            _verifySection.Visible = _recentSection.Visible = true;
            ApplyOverviewSections(snapshot, fresh, verifyModel);
        }
        else
        {
            _primaryProjectKey = "";
            _primaryView = default;
        }

        if (fresh && RouterJson.Integer(snapshot.View, "queuedCount") > 0) SetEmptyTopTable(_detailsPage, _queue, false);
        _freshness.Text = fresh ? "更新于 " + snapshot.ReceivedAt.ToLocalTime().ToString("HH:mm:ss") : "数据过期 · 状态未确认";
        _freshness.ForeColor = fresh ? UiTokens.Muted : UiTokens.Negative;
        UpdateControls();
    }

    internal void ApplyUnavailable(string message)
    {
        _available = false;
        _recentFallbackItems = [];
        var localQueueUnavailable = message.StartsWith("Router 监视进程在线", StringComparison.Ordinal);
        var timedOut = message.Contains("超时", StringComparison.Ordinal);
        _freshness.Text = localQueueUnavailable ? "队列暂不可用 · 状态未确认"
            : timedOut ? "响应超时 · 状态未确认"
            : "连接中断 · 状态未确认";
        _freshness.ForeColor = localQueueUnavailable || timedOut ? UiTokens.Warning : UiTokens.Negative;
        _headline.Text = "状态未确认"; _headline.Accent = RouterVisualPalette.State("warning"); _headline.Invalidate();
        _primaryHeadline.Text = "状态未确认"; _primaryHeadline.Accent = RouterVisualPalette.State("warning"); _primaryHeadline.Invalidate();
        if (_tabDetails.BadgeText.Length > 0)
        {
            _tabDetails.BadgeText = "";
            _tabStrip.PerformLayout();
            _tabStrip.Parent?.PerformLayout();
        }
        if (_snapshot is { } snapshot) ApplyDetailsCurrentTask(snapshot, fresh: false);
        _verifyBoard.Update(RouterVerifyOverviewModel.Empty);
        _recentFeed.Update([], "");
        _verifySection.Visible = _recentSection.Visible = false;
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
        _active.Visible = _primarySingle.Visible = _primaryQueueBadge.Visible = false;
        _primaryLogicalHeight = 56;
        _notice.Text = _viewFailureNotice = message;
        SyncOverviewLayout();
        FitPanel();
        UpdateControls();
    }

    internal async Task SelectProjectAsync(string key)
    {
        if (_controlling) return;
        if (!_pinned) RequestPinChange(true);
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
        await SwitchObservedProjectAsync(key);
    }

    private async Task SwitchObservedProjectAsync(string key)
    {
        ResetObservedProject(key);
        await RefreshViewAsync(forceHistory: false);
    }

    private void ResetObservedProject(string key)
    {
        _project = key;
        _generation++;
        ResetPages(clearHistoryCache: false);
        _snapshot = null; _available = false;
        _headline.Text = "读取中"; _task.Text = ""; _detail.Text = ""; _source.Text = ""; _metrics.Text = "";
        _headline.Accent = UiTokens.Muted; _headline.Invalidate();
        _currentMenuButton.Visible = key != RouterMonitorClient.AllProjects;
        SyncDetailsLayout();
        UpdateControls();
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
        _recentFallbackItems = [];
        _recentFeed.Update([], "");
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
            var throughput = RouterTaskPresentation.ReconcileScopedTotal(
                RouterTaskPresentation.SummarizeDailyThroughput(
                    RouterJson.Rows(metadata, "days"),
                    today,
                    day),
                total,
                RouterJson.Integer(counts, "completed"),
                failed,
                counts.ValueKind == JsonValueKind.Object);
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
            if (offset == 0 && project == RouterMonitorClient.AllProjects)
            {
                _recentFallbackItems = kind == "all" && outcome == "finished" && string.IsNullOrWhiteSpace(query)
                    && _historyScope != RouterHistoryRangeKind.Day && _available && snapshot.IsFresh(DateTimeOffset.UtcNow)
                    ? slice.Items.Take(5).Select(ToFallbackRecentItem).ToArray() : [];
                if (!_verifyBoard.Model.Available || _verifyBoard.Model.RecentSubmissions.Count == 0)
                    _recentFeed.Update(_recentFallbackItems, HistorySource);
                FitPanel();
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
                if (project == RouterMonitorClient.AllProjects && offset == 0)
                {
                    _recentFallbackItems = [];
                    if (_verifyBoard.Model.RecentSubmissions.Count == 0) _recentFeed.Update([], "读取失败");
                }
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

    private static bool Expected(Exception e) => e is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException or InvalidOperationException or RouterCompatibilityException;

    private string RecordReadFailure(string operation, string project, Exception error)
    {
        var code = AppDiagnostics.MonitorFailureCode(error);
        if (_recordReadFailures)
            AppDiagnostics.RecordMonitorFailure("router", operation, project, code,
                error is HttpRequestException { StatusCode: { } status } ? (int)status : error is RouterMonitorHttpException monitor ? (int)monitor.HttpStatus : null);
        return code;
    }
}
