using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed partial class RouterMonitorForm
{
    private RouterSnapshot? _snapshot;
    private CancellationTokenSource? _switchRequest;
    private string? _switchTarget;
    private bool Switching => _switchRequest is not null;
    private bool _refreshing, _refreshHistoryRequested, _controlling, _available;
    private int _queueOffset, _historyOffset, _generation, _historyGeneration, _queuePageSize = 3, _historyPageSize = 5, _queueTotal, _historyTotal;
    private bool _modal, _filtersVisible;
    private DateTimeOffset _historyReadAt, _historyAttemptAt;
    private readonly RouterHistoryBuffer _historyBuffer = new();
    // Only the read-only aggregate may be reused, and only during this exact poll.
    private (RouterSnapshot Snapshot, JsonElement Page, int Limit)? _overviewQueue;
    private CancellationTokenSource? _historyRequest, _queueRequest, _prefetchRequest;
    private Task<JsonElement>? _historyLoad, _prefetchLoad;
    private string _historyLoadKey = "", _prefetchKey = "";
    private int _historyLoadOffset = -1, _historyLoadLimit, _queueGeneration;
    private string? _displayedHistoryKey;
    private readonly record struct HistoryQuery(string Project, string Kind, string Outcome, string Day, string Search,
        DateOnly Today, string Key, string DaysKey);

    private HistoryQuery CurrentHistoryQuery(RouterSnapshot snapshot)
    {
        var today = DateOnly.FromDateTime(DateTime.Now);
        var project = snapshot.ProjectKey;
        var kind = Key(_kind);
        var outcome = Key(_outcome);
        var day = EffectiveHistoryDay(today);
        var search = _query.Text;
        return new(project, kind, outcome, day, search, today,
            HistoryKey(snapshot, project, kind, outcome, day, search),
            HistoryKey(snapshot, project, kind, outcome, "", search));
    }

    private static string HistoryKey(RouterSnapshot snapshot, string project, string kind, string outcome, string day, string search) =>
        JsonSerializer.Serialize(new[] { snapshot.InstanceId, project, kind, outcome, day, search });

    private async Task<JsonElement> ReadHistoryWindowAsync(RouterSnapshot snapshot, HistoryQuery query,
        int offset, int limit, CancellationToken token)
    {
        if (!_sharedWorkspace || query.Project != RouterMonitorClient.AllProjects || offset != 0
            || !RouterJson.IsHex(_primaryProjectKey, 64))
            return await _client.HistoryPageAsync(snapshot, query.Kind, query.Outcome, query.Day, query.Search, offset, token, limit, _lastGoodSlotRegistry, _verifyConfiguredConfirmed);

        var primary = _primaryProjectKey;
        var generation = _generation;
        var (page, projectHistory) = await _client.OverviewHistoryPageAsync(snapshot, primary, query.Kind,
            query.Outcome, query.Day, query.Search, limit, token, _lastGoodSlotRegistry, _verifyConfiguredConfirmed);
        token.ThrowIfCancellationRequested();
        if (projectHistory is { } history && !IsDisposed && generation == _generation
            && _snapshot?.InstanceId == snapshot.InstanceId)
        {
            var actualPrimarySig = ComputeReturnedHistorySignature(snapshot, history, primary, out var primaryLagging);
            if (!primaryLagging)
            {
                var key = HistoryKey(snapshot, primary, query.Kind, query.Outcome, query.Day, query.Search);
                _historyBuffer.Store(key, history, limit, actualPrimarySig,
                    HistoryKey(snapshot, primary, query.Kind, query.Outcome, "", query.Search));
            }
        }
        return page;
    }

    private bool _queueLoading, _applyingQueue, _queueReady, _historyDeferredWhileHidden;
    private bool _presentWarmHistory;
    private string _viewFailureNotice = "";
    private string _historySignature = "";
    private string _historySnapshotVersion = "";
    private bool _historyLagging;
    private RouterDailyThroughput? _committedHistoryMetrics;
    private string _committedHistoryMetricsTooltip = "";
    private RouterHistoryRangeKind _historyScope = RouterHistoryRangeKind.Today;
    private string _customHistoryDay = "all";
    private string _project;

    // Independent Verify state machine: capability, configured lock, observation freshness, and slot identity are decoupled.
    // _negotiatedInstanceId persists across hidden project resets so instance switches are never bypassed.
    private string _negotiatedInstanceId = "";
    private bool _verifyConfiguredConfirmed;
    private VerifySupportState _verifySupport = VerifySupportState.Unknown;
    private VerifyObservationState _verifyObservation = VerifyObservationState.Loading;
    private string _verifyInstanceId = "";
    private JsonElement? _lastGoodVerifyOverview;
    private RouterVerifyOverviewModel? _lastGoodVerifyModel;
    private VerifySlotRegistry _lastGoodSlotRegistry = VerifySlotRegistry.Empty;
    private DateTimeOffset? _lastSuccessfulVerifyAt;
    private (string InstanceId, string ProjectKey, JsonElement Page, JsonElement[] Items, int Limit, bool HasVerifyPrefix)? _lastGoodQueuePage;
    private bool _queueVerifyStale;
    private bool _instanceSyncPending;
    private string _stablePrimaryProjectKey = "";

    private RouterVerifyOverviewModel ResolveVerifyBoardModel()
    {
        if (_verifySupport != VerifySupportState.Supported)
            return RouterVerifyOverviewModel.Empty;
        if (_lastGoodVerifyModel is { } retained)
            return retained with { ObservationState = _verifyObservation };
        return RouterVerifyOverviewModel.Placeholder(_verifyObservation);
    }

    private void UpdateVerifyState(RouterSnapshot snapshot, DateTimeOffset now, bool instanceChanged)
    {
        if (instanceChanged)
        {
            _negotiatedInstanceId = snapshot.InstanceId;
            _verifyInstanceId = snapshot.InstanceId;
            _verifyConfiguredConfirmed = false;
            _instanceSyncPending = true;
            _lastGoodQueuePage = null;
            _queueVerifyStale = false;
            _historyLagging = false;
            _historySnapshotVersion = "";
            _stablePrimaryProjectKey = "";
            // Never carry prior instance's overview payload, board model, or slot registry across monitor instances.
            _lastGoodVerifyOverview = null;
            _lastGoodVerifyModel = null;
            _lastGoodSlotRegistry = VerifySlotRegistry.Empty;
            _lastSuccessfulVerifyAt = null;

            if (!snapshot.SupportsVerifyOverview)
            {
                _verifySupport = VerifySupportState.Legacy;
                _verifyObservation = VerifyObservationState.Unavailable;
                return;
            }

            var newOutcome = snapshot.EffectiveVerifyOutcome;
            if (newOutcome == VerifyFetchOutcome.NotConfigured)
            {
                // Direct-only host on new instance: operate cleanly without blocking Direct UI or controls.
                _verifySupport = VerifySupportState.Legacy;
                _verifyObservation = VerifyObservationState.Unavailable;
                return;
            }

            _verifySupport = VerifySupportState.Supported;
            if (newOutcome == VerifyFetchOutcome.Ok && snapshot.VerifyOverview is { } freshOverview)
            {
                _verifyConfiguredConfirmed = true;
                var obs = VerifyQueue.EvaluateObservation(freshOverview, now);
                _lastGoodVerifyOverview = freshOverview;
                _lastGoodSlotRegistry = VerifySlotRegistry.Merge(VerifySlotRegistry.Empty, freshOverview, snapshot.Projects);
                _lastGoodVerifyModel = RouterVerifyOverviewModel.Parse(freshOverview, now, allowStale: true);
                _verifyObservation = obs;
                _lastSuccessfulVerifyAt = obs is VerifyObservationState.Fresh or VerifyObservationState.Delayed ? now : null;
            }
            else
            {
                if (VerifyQueue.IsExplicitlyConfigured(snapshot.VerifyOverview))
                    _verifyConfiguredConfirmed = true;
                _lastGoodSlotRegistry = VerifySlotRegistry.Merge(VerifySlotRegistry.Empty, null, snapshot.Projects);
                _verifyObservation = VerifyObservationState.Unavailable;
            }
            return;
        }

        if (_negotiatedInstanceId.Length == 0) _negotiatedInstanceId = snapshot.InstanceId;
        if (_verifyInstanceId.Length == 0) _verifyInstanceId = snapshot.InstanceId;

        var outcome = snapshot.EffectiveVerifyOutcome;
        if (outcome == VerifyFetchOutcome.Ok || VerifyQueue.IsExplicitlyConfigured(snapshot.VerifyOverview))
            _verifyConfiguredConfirmed = true;

        // Capability negotiation is strictly monotonic once configured v5 is confirmed on this monitor instance.
        if (snapshot.SupportsVerifyOverview)
        {
            if (outcome == VerifyFetchOutcome.NotConfigured && !_verifyConfiguredConfirmed)
            {
                _verifySupport = VerifySupportState.Legacy;
                _verifyObservation = VerifyObservationState.Unavailable;
                _lastGoodVerifyOverview = null;
                _lastGoodVerifyModel = null;
                _lastGoodSlotRegistry = VerifySlotRegistry.Empty;
                return;
            }
            _verifySupport = VerifySupportState.Supported;
        }
        else if (_verifySupport != VerifySupportState.Supported)
        {
            _verifySupport = VerifySupportState.Legacy;
        }

        if (_verifySupport != VerifySupportState.Supported)
        {
            _verifyObservation = VerifyObservationState.Unavailable;
            _lastGoodVerifyOverview = null;
            _lastGoodVerifyModel = null;
            _lastGoodSlotRegistry = VerifySlotRegistry.Empty;
            return;
        }

        // Always absorb explicit project-catalog slot identities even while overview is temporarily unavailable.
        _lastGoodSlotRegistry = VerifySlotRegistry.Merge(_lastGoodSlotRegistry, null, snapshot.Projects);

        if (outcome == VerifyFetchOutcome.Ok && snapshot.VerifyOverview is { } overview)
        {
            var obs = VerifyQueue.EvaluateObservation(overview, now);
            _lastGoodVerifyOverview = overview;
            _lastGoodSlotRegistry = VerifySlotRegistry.Merge(_lastGoodSlotRegistry, overview, snapshot.Projects);
            _lastGoodVerifyModel = RouterVerifyOverviewModel.Parse(overview, now, allowStale: true);
            _verifyObservation = obs;
            if (obs is VerifyObservationState.Fresh or VerifyObservationState.Delayed)
                _lastSuccessfulVerifyAt = now;
        }
        else if (_lastGoodVerifyModel is not null)
        {
            // Configured v5 encountering transient failure, corrupt/incomplete structure, or sudden configured=false:
            // retain last confirmed board and slot ownership in read-only unavailable state.
            _verifyObservation = VerifyObservationState.Unavailable;
        }
        else
        {
            _verifyObservation = snapshot.VerifyOverview is null
                ? VerifyObservationState.Loading
                : VerifyObservationState.Unavailable;
        }
    }

    private void PrepareInstanceSwitch()
    {
        CancelPageReads();
        _queueReady = false;
        _queueOffset = _historyOffset = _queueTotal = _historyTotal = 0;
        _queueHeading.Text = "排队";
        _historySummary.Text = "";
        _historySummary.Visible = true;
        _queuePage.Text = _historyPage.Text = "";
        _queue.EmptyTitle = "正在同步新实例队列…";
        _history.EmptyTitle = "正在同步新实例历史…";
        _queue.Rows.Clear();
        _history.Rows.Clear();
        ClearHistoryMetrics();
        _displayedHistoryKey = null;
        _historyReadAt = _historyAttemptAt = default;
        _historySignature = "";
        _historySnapshotVersion = "";
        _historyLagging = false;
        _historyBuffer.Clear();
        _overviewQueue = null;
        if (_historyScope == RouterHistoryRangeKind.Day)
        {
            _historyScope = RouterHistoryRangeKind.Today;
            _customHistoryDay = "all";
            SyncHistoryScopeButtons();
        }
        RemoveDynamicMissingCliFilter();
        SyncBodyLayout();
    }

    private void RemoveDynamicMissingCliFilter()
    {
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

    internal void ApplySnapshot(RouterSnapshot snapshot)
    {
        // Compare against the persistent negotiated instance ID so hidden project resets (_snapshot = null)
        // can never bypass instance-switch detection and leak prior v5 state into a new/Legacy monitor.
        var instanceChanged = _negotiatedInstanceId.Length > 0
            && !string.Equals(_negotiatedInstanceId, snapshot.InstanceId, StringComparison.Ordinal);
        if (instanceChanged) PrepareInstanceSwitch();
        var now = NowUtc();
        if (_overviewQueue is { } queue && !VerifyQueue.CanReuse(queue.Snapshot, snapshot, now))
            _overviewQueue = null;
        var sameObservation = !instanceChanged && _sharedWorkspace && _available && _snapshot is { } shown
            && shown.InstanceId == snapshot.InstanceId && shown.ReceivedAt == snapshot.ReceivedAt
            && VerifyQueue.CanReuse(shown, snapshot, now) && shown.ProjectKey != snapshot.ProjectKey;
        _snapshot = snapshot;
        _project = snapshot.ProjectKey;
        _available = true;
        if (_notice.Text == _viewFailureNotice) _notice.Text = "";
        _viewFailureNotice = "";

        UpdateVerifyState(snapshot, now, instanceChanged);

        var directFresh = snapshot.IsFresh(now);
        if (sameObservation && directFresh)
        {
            SyncProjectSelection(snapshot);
            SyncBodyLayout();
            ShowFreshness(snapshot, directFresh);
            UpdateControls();
            return;
        }

        // Verify observation freshness is completely independent of Direct Core's 10s snapshot window.
        var verifyModel = ResolveVerifyBoardModel();
        var tone = directFresh ? RouterJson.Text(snapshot.View, "tone") : "warning";
        var brandTone = directFresh && snapshot.ForProject(RouterMonitorClient.AllProjects) is { } overview
            ? RouterJson.Text(overview.View, "tone") : tone;
        if (directFresh && brandTone is "" or "idle" && verifyModel.Available
            && _verifyObservation is VerifyObservationState.Fresh or VerifyObservationState.Delayed)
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

        if (!_sharedWorkspace) ApplyDetailsCurrentTask(snapshot, directFresh);
        if (_sharedWorkspace || snapshot.ProjectKey == RouterMonitorClient.AllProjects)
        {
            ApplyOverviewSections(snapshot.ForProject(RouterMonitorClient.AllProjects) ?? snapshot, directFresh, verifyModel);
        }
        else
        {
            // Single-project mode hides the overview section visually without destroying retained Verify observations.
            _primaryProjectKey = "";
            _primaryView = default;
            _verifyBoard.Update(verifyModel);
            SyncProjectPicker(snapshot);
        }

        SyncBodyLayout();
        ShowFreshness(snapshot, directFresh);
        UpdateControls();
    }

    private void ShowFreshness(RouterSnapshot snapshot, bool directFresh)
    {
        var verifyDegraded = _verifySupport == VerifySupportState.Supported
            && _verifyObservation != VerifyObservationState.Fresh;
        _freshness.Visible = _details || !directFresh || verifyDegraded || _instanceSyncPending;

        if (_instanceSyncPending)
        {
            _freshness.Text = "实例切换 · 同步中";
            _freshness.ForeColor = UiTokens.Warning;
            return;
        }
        if (!directFresh)
        {
            _freshness.Text = "数据过期 · 状态未确认";
            _freshness.ForeColor = UiTokens.Negative;
            return;
        }
        if (_verifySupport == VerifySupportState.Supported)
        {
            switch (_verifyObservation)
            {
                case VerifyObservationState.Stale:
                    _freshness.Text = "验证池过期 · 只读";
                    _freshness.ForeColor = UiTokens.Negative;
                    return;
                case VerifyObservationState.Unavailable:
                    _freshness.Text = "验证池暂不可用 · 保留上次状态";
                    _freshness.ForeColor = UiTokens.Warning;
                    return;
                case VerifyObservationState.Delayed:
                    _freshness.Text = "验证池更新延迟";
                    _freshness.ForeColor = UiTokens.Warning;
                    return;
                case VerifyObservationState.Loading:
                    _freshness.Text = "验证池同步中…";
                    _freshness.ForeColor = UiTokens.Muted;
                    return;
            }
        }
        _freshness.Text = "更新于 " + snapshot.ReceivedAt.ToLocalTime().ToString("HH:mm:ss");
        _freshness.ForeColor = UiTokens.Muted;
    }

    internal void ApplyUnavailable(string message)
    {
        _available = false;
        _freshness.Visible = true;
        var localQueueUnavailable = message.StartsWith("Router 监视进程在线", StringComparison.Ordinal);
        var timedOut = message.Contains("超时", StringComparison.Ordinal);
        _freshness.Text = localQueueUnavailable ? "队列暂不可用 · 状态未确认"
            : timedOut ? "响应超时 · 状态未确认"
            : "连接中断 · 状态未确认";
        _freshness.ForeColor = localQueueUnavailable || timedOut ? UiTokens.Warning : UiTokens.Negative;
        _primaryHeadline.Text = "状态未确认"; _primaryHeadline.Accent = RouterVisualPalette.State("warning");
        if (_snapshot is { } snapshot) ApplyDetailsCurrentTask(snapshot, fresh: false);
        if (HasRetainedVerifyView)
        {
            // Keep the last confirmed v5 layout and slot ownership intact as read-only during transient outages.
            _verifyObservation = VerifyObservationState.Unavailable;
            _verifyBoard.Update(ResolveVerifyBoardModel());
            if (_queueReady && _queue.RowCount > 0)
            {
                _queueVerifyStale = true;
                if (!_queueHeading.Text.Contains("状态未确认", StringComparison.Ordinal)
                    && !_queueHeading.Text.Contains("已过期", StringComparison.Ordinal))
                    _queueHeading.Text += " · 状态未确认";
            }
        }
        else
        {
            _verifyBoard.Update(RouterVerifyOverviewModel.Empty);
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
            _active.Visible = _primarySingle.Visible = _primaryDetail.Visible = false;
            _primaryLogicalHeight = 56;
        }
        _notice.Text = _viewFailureNotice = message;
        SyncBodyLayout();
        FitPanel();
        UpdateControls();
    }

    // Clicks toggle. A command always selects its exact requested project.
    private Task ToggleProjectAsync(string key) =>
        SelectProjectAsync(key == (_switchTarget ?? _project) ? RouterMonitorClient.AllProjects : key);

    private async Task<RouterSnapshot?> ReadSnapshotAsync(string key, CancellationToken token)
    {
        var value = _sharedWorkspace
            ? (await _client.SnapshotAsync(RouterMonitorClient.AllProjects, token, includeProjectKey: key)).ForProject(key)
            : await _client.SnapshotAsync(key, token);
        return value?.ProjectKey == key ? value : null;
    }

    private void CancelSwitch()
    {
        var request = _switchRequest;
        if (request is null) return;
        _switchRequest = null;
        _switchTarget = null;
        request.Cancel();
        if (!IsDisposed && !Disposing)
        {
            if (_snapshot is { } current) ShowFreshness(current, _available && current.IsFresh(NowUtc()));
            UpdateControls();
        }
    }

    private static async Task<bool> StillReadingAsync(Task read, CancellationToken token)
    {
        await Task.WhenAny(read, Task.Delay(350, token));
        return !read.IsCompleted && !token.IsCancellationRequested;
    }

    internal async Task SelectProjectAsync(string key)
    {
        if (_controlling || IsDisposed) return;
        if (key != RouterMonitorClient.AllProjects && !RouterJson.IsHex(key, 64)) return;
        if (!_pinned) RequestPinChange(true, activate: false);
        CancelSwitch();
        _tips.Hide();
        if (key == _project)
        {
            if (_snapshot is null) await RefreshViewAsync();
            return;
        }

        using var request = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        _switchRequest = request;
        _switchTarget = key;
        var pending = false;
        try
        {
            // The displayed snapshot, rows and statistics remain bound to one project until
            // all parts of the next frame are ready. No native paint lock spans a read.
            var load = LoadProjectAsync(key, request.Token);
            if (!load.IsCompleted)
            {
                // Switching guards every command immediately. Delay visual busy
                // state so normal reads never dim and relight the whole toolbar.
                if (_filtersVisible) SetFilterInputsEnabled(false);
                if (await StillReadingAsync(load, request.Token) && !IsDisposed)
                {
                    pending = true;
                    UpdateControls();
                    _freshness.Text = "正在切换…";
                    _freshness.ForeColor = UiTokens.Muted;
                    _freshness.Visible = true;
                }
            }
            var page = await load;
            if (IsDisposed || request.IsCancellationRequested || _switchRequest != request) return;
            _switchRequest = null;
            _switchTarget = null;
            if (_snapshot is { } current && current.InstanceId != page.Snapshot.InstanceId)
            {
                // Re-establish the displayed scope and invalidate the old instance's cache first.
                _available = false;
                UpdateControls();
                await RefreshViewAsync();
                return;
            }
            ApplyProject(page);
        }
        catch (OperationCanceledException) when (request.IsCancellationRequested) { }
        catch (Exception error) when ((_switchRequest == request || request.IsCancellationRequested) && Expected(error))
        {
            if (request.IsCancellationRequested || IsDisposed) return;
            RecordReadFailure("selection", key, error);
            _freshness.Text = "切换失败 · 保留原范围";
            _freshness.ForeColor = UiTokens.Warning;
            _freshness.Visible = true;
        }
        finally
        {
            if (_switchRequest == request)
            {
                _switchRequest = null;
                _switchTarget = null;
                if ((pending || _filtersVisible) && !IsDisposed) UpdateControls();
            }
        }
    }

    private sealed record ProjectPage(RouterSnapshot Snapshot, HistoryQuery Query,
        JsonElement Queue, JsonElement[] Items, int QueueLimit, RouterHistorySlice History);

    private async Task<ProjectPage> LoadProjectAsync(string key, CancellationToken token)
    {
        var now = NowUtc();
        var next = _sharedWorkspace && _available && _snapshot is { } last && last.IsFresh(now)
            && now - last.ReceivedAt < TimeSpan.FromMilliseconds(_timer.Interval) ? last.ForProject(key) : null;
        next ??= await ReadSnapshotAsync(key, token);
        token.ThrowIfCancellationRequested();
        if (next is null) throw new InvalidDataException("Unknown registered project.");

        var query = CurrentHistoryQuery(next);
        var limit = _inlineQueue && next.QueuedCount > 0 ? QueuePreviewRows : PageRows(_queue);
        var fallbackVerify = _verifySupport == VerifySupportState.Supported && next.InstanceId == _verifyInstanceId
            ? _lastGoodVerifyOverview
            : null;
        var queue = key == RouterMonitorClient.AllProjects && _overviewQueue is { } cached && cached.Limit == limit
            && VerifyQueue.CanReuse(cached.Snapshot, next, NowUtc())
            ? Task.FromResult(cached.Page)
            : _client.WaitingPageAsync(next, 0, token, limit, _lastGoodSlotRegistry, fallbackVerify);
        var signature = ComputeHistorySignature(next);
        var hasSlice = TryFirstHistory(query, signature, out var history);
        var window = _details ? RouterHistoryBuffer.Capacity : MaxPageRows;
        var read = hasSlice ? null : ReadHistoryWindowAsync(next, query, 0, window, token);
        if (read is not null) await Task.WhenAll(queue, read);
        var page = await queue;
        token.ThrowIfCancellationRequested();
        var items = QueueItems(page, limit);
        if (read is not null)
        {
            var loadedHistory = await read;
            var actualSig = ComputeReturnedHistorySignature(next, loadedHistory, out _);
            _historyBuffer.Store(query.Key, loadedHistory, window, actualSig, query.DaysKey);
            if (!_historyBuffer.TryRead(query.Key, 0, MaxPageRows, out history))
                throw new InvalidDataException("Missing first page.");
        }
        return new(next, query, page, items, limit, history!);
    }

    private bool TryFirstHistory(HistoryQuery query, string signature, out RouterHistorySlice? history)
    {
        if (!_historyBuffer.TryRead(query.Key, 0, MaxPageRows, out history) || history is null
            || NowUtc() - history.CapturedAt >= HistoryRefreshInterval
            || history.VerifyStale)
            return false;
        if (_historySnapshotVersion.Length > 0 && history.VerifySnapshotVersion.Length > 0
            && !string.Equals(history.VerifySnapshotVersion, _historySnapshotVersion, StringComparison.Ordinal))
            return false;
        return history.Signature == signature
            || (_historySnapshotVersion.Length > 0 && history.Signature == $"{signature}|snap:{_historySnapshotVersion}");
    }

    private bool TryRestoreOverview()
    {
        if (!_sharedWorkspace || !_available || !_queueReady || _historyDeferredWhileHidden
            || _overviewQueue is not { } cached || _snapshot is null
            || !VerifyQueue.CanReuse(cached.Snapshot, _snapshot, NowUtc())) return false;
        var query = CurrentHistoryQuery(cached.Snapshot);
        if (!TryFirstHistory(query, ComputeHistorySignature(cached.Snapshot), out var history)) return false;
        ApplyProject(new(cached.Snapshot, query, cached.Page, QueueItems(cached.Page, cached.Limit), cached.Limit, history!));
        return true;
    }

    private void ApplyProject(ProjectPage page)
    {
        var next = page.Snapshot;
        _generation++;
        CancelPageReads();
        _queueOffset = _historyOffset = 0;
        _queuePageSize = page.QueueLimit;
        _queueTotal = RouterJson.Integer(page.Queue, "total");
        _queueReady = true;
        _historyDeferredWhileHidden = false;
        _historyAttemptAt = NowUtc();
        ApplySnapshot(next);
        ApplyQueuePage(page.Queue, page.Items, "");
        _historyPageSize = MaxPageRows;
        ApplyHistorySlice(next, page.Query, page.History, "");
    }

    private void ResetObservedProject(string key)
    {
        _project = key;
        if (_snapshot is { } current) SyncProjectPicker(current);
        _generation++;
        ResetPages(clearHistoryCache: false);
        _snapshot = null; _available = false;
        _currentMenuButton.Visible = key != RouterMonitorClient.AllProjects;
        SyncBodyLayout();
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

    private void CancelPageReads()
    {
        _queueGeneration++;
        _queueRequest?.Cancel(); _queueRequest?.Dispose(); _queueRequest = null;
        _queueLoading = false;
        _historyGeneration++;
        _historyRequest?.Cancel(); _historyRequest?.Dispose(); _historyRequest = null;
        _historyLoad = null; _historyLoadKey = ""; _historyLoadOffset = -1;
        CancelPrefetch();
    }

    private void ResetPages(bool clearHistoryCache = true)
    {
        CancelPageReads();
        _queueReady = false;
        _queueOffset = _historyOffset = _queueTotal = _historyTotal = 0;
        _queueHeading.Text = "排队"; _historySummary.Text = "";
        _historySummary.Visible = true;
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
        SyncBodyLayout();
        _displayedHistoryKey = null;
        _historyReadAt = _historyAttemptAt = default; _historySignature = "";
        _historySnapshotVersion = "";
        _historyLagging = false;
        if (clearHistoryCache)
        {
            _historyBuffer.Clear();
            _overviewQueue = null;
            _lastGoodQueuePage = null;
            RemoveDynamicMissingCliFilter();
        }
    }

    private string ComputeHistorySignaturePrefix(RouterSnapshot snapshot, string project, out JsonElement? verifyOverview)
    {
        var view = project == snapshot.ProjectKey ? snapshot.View : snapshot.ProjectViews.GetValueOrDefault(project);
        var recorded = 0;
        var pending = 0;
        foreach (var row in snapshot.Projects.EnumerateArray())
        {
            if (project != RouterMonitorClient.AllProjects && RouterJson.Text(row, "key") != project) continue;
            recorded += RouterJson.Integer(row, "recorded");
            pending += RouterJson.Integer(row, "pending");
        }
        verifyOverview = VerifyQueue.HasValidStructure(snapshot.VerifyOverview)
            ? snapshot.VerifyOverview
            : (snapshot.InstanceId == _verifyInstanceId ? _lastGoodVerifyOverview : null);
        var effectiveDirectOnly = _verifySupport == VerifySupportState.Legacy
            && !_verifyConfiguredConfirmed
            && snapshot.EffectiveVerifyOutcome == VerifyFetchOutcome.NotConfigured;
        var sourceKind = effectiveDirectOnly ? "d"
            : snapshot.SupportsVerifyHistory ? "vh"
            : snapshot.SupportsVerifyOverview ? "vo"
            : "d";
        var scope = VerifyHistory.ResolveScope(snapshot, project, _lastGoodSlotRegistry).ToQueryValue();
        return $"{snapshot.InstanceId}|{project}|{sourceKind}|{scope}|{recorded}|{pending}|{RouterJson.Text(view, "requestId")}|";
    }

    private string ComputeHistorySignature(RouterSnapshot snapshot, string? projectKey = null)
    {
        var project = projectKey ?? snapshot.ProjectKey;
        var prefix = ComputeHistorySignaturePrefix(snapshot, project, out var verifyOverview);
        var verifySignature = VerifyHistory.Signature(verifyOverview, NowUtc());
        return prefix + verifySignature;
    }

    // Bind cached history entries to the actual returned Verify response revision/stale status
    // rather than stamping them with the request-time overview historyRevision.
    private string ComputeReturnedHistorySignature(RouterSnapshot snapshot, JsonElement page, out bool lagging) =>
        ComputeReturnedHistorySignature(snapshot, page, projectKey: null, out lagging);

    private string ComputeReturnedHistorySignature(RouterSnapshot snapshot, JsonElement page, string? projectKey, out bool lagging)
    {
        var project = projectKey ?? snapshot.ProjectKey;
        var prefix = ComputeHistorySignaturePrefix(snapshot, project, out var verifyOverview);
        var overviewRev = verifyOverview is { ValueKind: JsonValueKind.Object } ov
            ? VerifyHistory.ReadRevision(ov, "historyRevision")
            : "";
        var actualRev = RouterJson.Text(page, "verifyRevision");
        var actualSnap = RouterJson.Text(page, "verifySnapshotVersion");
        var actualStale = RouterJson.Boolean(page, "verifyStale");
        lagging = actualStale
            || (overviewRev.Length > 0 && actualRev.Length > 0 && !string.Equals(actualRev, overviewRev, StringComparison.Ordinal));

        var verifySegment = actualRev.Length > 0
            ? "rev:" + actualRev
            : VerifyHistory.Signature(verifyOverview, NowUtc());
        if (actualSnap.Length > 0) verifySegment += "|snap:" + actualSnap;
        if (actualStale) verifySegment += "|stale";
        return prefix + verifySegment;
    }

    internal async Task RefreshViewAsync(bool forceHistory = false, bool backgroundWarm = false)
    {
        if (_controlling || Switching || IsDisposed) return;
        if (_refreshing)
        {
            _refreshHistoryRequested |= forceHistory;
            return;
        }
        _refreshing = true;
        var generation = _generation;
        try
        {
            var snapshot = await ReadSnapshotAsync(_project, _stop.Token);
            if (!Switching && generation == _generation && !IsDisposed)
            {
                if (snapshot is null || _project != snapshot.ProjectKey)
                {
                    ApplyUnavailable("项目已不可用，请返回全部项目");
                    return;
                }
                ApplySnapshot(snapshot);
            }
        }
        catch (Exception e) when (Expected(e))
        {
            if (!Switching && !IsDisposed && !_stop.IsCancellationRequested && generation == _generation)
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

        if (Switching || IsDisposed || _stop.IsCancellationRequested) return;
        forceHistory |= _refreshHistoryRequested;
        _refreshHistoryRequested = false;
        if (generation != _generation)
        {
            if (_snapshot is null) await RefreshViewAsync(forceHistory, backgroundWarm);
            return;
        }
        if (!_available || _snapshot is null) return;

        var now = NowUtc();
        var historyIdle = _historyLoad is not { IsCompleted: false };
        var expectedSignature = ComputeHistorySignature(_snapshot);
        var signatureChanged = _historySignature != expectedSignature
            && !(_historySnapshotVersion.Length > 0 && _historySignature == $"{expectedSignature}|snap:{_historySnapshotVersion}");
        if (backgroundWarm && _historyReadAt != default && signatureChanged)
            _historyDeferredWhileHidden = true;

        var lagRetryDue = _historyLagging && now - _historyAttemptAt >= HistoryLagRetryInterval;
        var historyDue = backgroundWarm
            ? historyIdle && _historyOffset == 0 && _historyReadAt == default
            : historyIdle && _historyOffset == 0 && (_historyReadAt == default
                || !InteractionOpen && ((_historyDeferredWhileHidden && signatureChanged)
                    || lagRetryDue
                    || (now - _historyAttemptAt >= HistoryRetryInterval
                        && (now - _historyReadAt >= HistoryRefreshInterval || signatureChanged))));
        if (!backgroundWarm && historyDue) _historyDeferredWhileHidden = false;

        var queueDue = !backgroundWarm || !_queueReady;
        var queue = queueDue ? RefreshQueueAsync() : Task.CompletedTask;
        var history = forceHistory ? HistoryAsync(forceRefresh: true)
            : historyDue ? HistoryAsync(forceRefresh: _historyReadAt != default, backgroundWarm: backgroundWarm)
            : !backgroundWarm && historyIdle && _historyReadAt != default && PageRows(_history) != _historyPageSize ? HistoryAsync()
            : Task.CompletedTask;

        await Task.WhenAll(queue, history);
        if (generation == _generation) MarkDataReady();
    }

    private void MarkDataReady()
    {
        if (!_openDataPending) return;
        _openDataPending = false;
        PerfTrace.Note($"router.panel.open-to-data {System.Diagnostics.Stopwatch.GetElapsedTime(_openDataStamp).TotalMilliseconds:0.00}ms");
    }

    private async Task PageQueueAsync(int pages)
    {
        if (!_available || !_queueReady || _controlling || Switching) return;
        var offset = PageOffset(_queueOffset, pages, _queuePageSize, _queueTotal);
        if (offset == _queueOffset) return;
        _queueOffset = offset;
        await RefreshQueueAsync(userInitiated: true);
    }

    private async Task PageHistoryAsync(int pages)
    {
        if (!_available || _controlling || Switching) return;
        var offset = PageOffset(_historyOffset, pages, _historyPageSize, _historyTotal);
        if (offset == _historyOffset) return;
        _historyOffset = offset;
        if (!TryShowCachedPage()) await HistoryAsync();
    }

    private static int PageOffset(int offset, int pages, int size, int total) =>
        (int)Math.Clamp(offset + (long)pages * size, 0, Math.Max(0, (total - 1) / size * size));

    internal async Task RefreshQueueAsync(bool userInitiated = false)
    {
        if (_snapshot is null || _controlling || Switching || IsDisposed || (_queueLoading && !userInitiated)) return;
        var sourceSnapshot = _snapshot;
        var project = sourceSnapshot.ProjectKey;
        var generation = _generation; var queueGeneration = ++_queueGeneration;
        _queueRequest?.Cancel(); _queueRequest?.Dispose();
        _queueRequest = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        var token = _queueRequest.Token;
        _queueLoading = true;
        try
        {
            SyncBodyLayout();
            _queuePageSize = _inlineQueue ? QueuePreviewRows : PageRows(_queue);
            var verifyUnconfirmed = _verifySupport == VerifySupportState.Supported
                && _verifyObservation is VerifyObservationState.Stale or VerifyObservationState.Unavailable;
            if (verifyUnconfirmed && !userInitiated && _queueReady
                && _lastGoodQueuePage is { } retained
                && retained.InstanceId == sourceSnapshot.InstanceId
                && retained.ProjectKey == project
                && retained.HasVerifyPrefix)
            {
                // Preserve the last complete merged queue page and mark it stale instead of overwriting with a Direct-only slice.
                MarkRetainedQueueStale();
                return;
            }

            for (var attempt = 0; attempt < 3; attempt++)
            {
                var fallbackVerify = _verifySupport == VerifySupportState.Supported && sourceSnapshot.InstanceId == _verifyInstanceId
                    ? _lastGoodVerifyOverview
                    : null;
                var load = _client.WaitingPageAsync(sourceSnapshot, _queueOffset, token, _queuePageSize, _lastGoodSlotRegistry, fallbackVerify);
                if (!load.IsCompleted && _pinned && _details && project != RouterMonitorClient.AllProjects
                    && _queue.SelectedRows.Count > 0 && (userInitiated || await StillReadingAsync(load, token))
                    && !IsDisposed && queueGeneration == _queueGeneration)
                    UpdateControls();
                var page = await load;
                if (generation != _generation || queueGeneration != _queueGeneration || IsDisposed) return;
                if (_queueOffset > 0 && _queueOffset >= RouterJson.Integer(page, "total"))
                {
                    page = await _client.WaitingPageAsync(sourceSnapshot, 0, token, _queuePageSize, _lastGoodSlotRegistry, fallbackVerify);
                    if (generation != _generation || queueGeneration != _queueGeneration || IsDisposed) return;
                }
                if (!_available || _snapshot is null || _snapshot.ProjectKey != project) return;

                if (_verifySupport == VerifySupportState.Supported)
                {
                    var currentVerifyState = _verifyObservation;
                    if (currentVerifyState is VerifyObservationState.Stale or VerifyObservationState.Unavailable)
                    {
                        if (_lastGoodQueuePage is { } prev
                            && prev.InstanceId == _snapshot.InstanceId
                            && prev.ProjectKey == project
                            && prev.HasVerifyPrefix
                            && RouterJson.Integer(page, "verifyWaiting") == 0)
                        {
                            // Never overwrite a complete merged Verify queue page with a Direct-only slice when Verify becomes unavailable.
                            MarkRetainedQueueStale();
                            return;
                        }
                        ApplyQueuePage(page, QueueItems(page, _queuePageSize), Selected(_queue), forceVerifyStale: true);
                        return;
                    }

                    if (!VerifyQueue.SamePayload(sourceSnapshot.VerifyOverview, _snapshot.VerifyOverview, NowUtc()))
                    {
                        sourceSnapshot = _snapshot;
                        continue;
                    }
                }
                ApplyQueuePage(page, QueueItems(page, _queuePageSize), Selected(_queue));
                return;
            }
            if (_queueReady && _queue.RowCount > 0)
            {
                _queueHeading.Text = "排队 · 更新中";
            }
            else
            {
                InvalidateWaitingPage();
            }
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

    private void MarkRetainedQueueStale()
    {
        _queueVerifyStale = true;
        var suffix = _verifyObservation == VerifyObservationState.Stale ? " · 已过期" : " · 状态未确认";
        if (!_queueHeading.Text.Contains("已过期", StringComparison.Ordinal)
            && !_queueHeading.Text.Contains("状态未确认", StringComparison.Ordinal))
        {
            _queueHeading.Text += suffix;
        }
        UpdateControls();
    }

    private static JsonElement[] QueueItems(JsonElement page, int limit)
    {
        var items = RouterJson.Rows(page, "items").ToArray();
        if (RouterJson.Field(page, "items").ValueKind != JsonValueKind.Array || RouterJson.Number(page, "total") is not >= 0
            || items.Length > limit) throw new InvalidDataException("Invalid queue page.");
        return items;
    }

    private void InvalidateWaitingPage()
    {
        _overviewQueue = null;
        _queueReady = false;
        _queueVerifyStale = false;
        _queueTotal = 0;
        _queueHeading.Text = "排队 · 待刷新";
        _queuePage.Text = "";
        _queueEmpty.Text = _queue.EmptyTitle = "等待重新读取";
        _queue.Columns["source"]!.HeaderText = "来源";
        _applyingQueue = true;
        try { _queue.Rows.Clear(); }
        finally { _applyingQueue = false; }
        _queue.Invalidate();
        SyncBodyLayout();
        UpdateControls();
    }

    private void ApplyQueuePage(JsonElement page, JsonElement[] items, string selected, bool forceVerifyStale = false)
    {
        var verifyStale = forceVerifyStale
            || RouterJson.Boolean(page, "verifyStale")
            || (_verifySupport == VerifySupportState.Supported
                && _verifyObservation is VerifyObservationState.Stale or VerifyObservationState.Unavailable);

        _applyingQueue = true;
        try
        {
            _queue.BindRows(items, selected, static (row, data) =>
            {
                var priority = RouterTaskPresentation.Priority(
                    RouterJson.Text(data, "queuePriority"), RouterJson.Text(data, "queuePriorityReason"));
                var task = RouterJson.Text(data, "task");
                var source = RouterJson.Text(data, "source");
                var tooltip = VerifyQueue.IsPoolRow(data) ? $"{task}\n验证池 · {source} · 只读" : task;
                RouterGrid.SetCell(row.Cells["task"]!, task, tooltip);
                RouterGrid.SetCell(row.Cells["priority"]!, priority.Label, priority.ToolTip);
                row.Cells["priority"]!.Tag = priority.Tone;
                RouterGrid.SetCell(row.Cells["source"]!, RouterTaskPresentation.Source(source), source);
                RouterGrid.SetCell(row.Cells["wait"]!, RouterJson.Text(data, "wait"));
            });
        }
        finally { _applyingQueue = false; }

        _queueOffset = RouterJson.Integer(page, "offset");
        _queueTotal = RouterJson.Integer(page, "total");
        _queueReady = true;
        _queueVerifyStale = verifyStale;
        if (_instanceSyncPending && _snapshot is not null && _snapshot.InstanceId == _verifyInstanceId)
            _instanceSyncPending = false;

        var waiting = RouterJson.Integer(page, "verifyWaiting");
        if (!verifyStale && _snapshot is { } currentSnapshot)
        {
            _lastGoodQueuePage = (currentSnapshot.InstanceId, currentSnapshot.ProjectKey, page, items, _queuePageSize, waiting > 0);
            if (_queueOffset == 0 && currentSnapshot.ProjectKey == RouterMonitorClient.AllProjects)
                _overviewQueue = (currentSnapshot, page, _queuePageSize);
        }

        _queue.Columns["source"]!.HeaderText = waiting == 0 ? "来源" : waiting == _queueTotal ? "等待原因" : "来源 / 等待原因";
        var baseHeading = waiting > 0 && waiting == _queueTotal ? $"等待分槽  ·  {waiting:N0}"
            : waiting > 0 ? $"排队 {_queueTotal:N0} · 待分槽 {waiting:N0}"
            : _queueTotal == 0 ? "排队" : $"排队  ·  {_queueTotal:N0}";
        _queueHeading.Text = verifyStale
            ? baseHeading + (_verifyObservation == VerifyObservationState.Stale ? " · 已过期" : " · 状态未确认")
            : baseHeading;
        var emptyText = _verifySupport == VerifySupportState.Supported
            && _verifyObservation is VerifyObservationState.Stale or VerifyObservationState.Unavailable or VerifyObservationState.Loading
            ? "验证池状态未确认"
            : "暂无排队任务";
        _queueEmpty.Text = emptyText;
        if (_queue.EmptyTitle != emptyText)
        {
            _queue.EmptyTitle = emptyText;
            _queue.Invalidate();
        }
        SyncBodyLayout();
        _queuePage.Text = PageLabel(_queueOffset, _queueTotal, _queuePageSize);
        UpdateControls();
    }

    internal async Task HistoryAsync(bool forceRefresh = false, bool backgroundWarm = false)
    {
        if (_snapshot is not { } snapshot || _controlling || Switching || IsDisposed) return;
        var generation = _generation;
        var historyGeneration = ++_historyGeneration;
        var request = CurrentHistoryQuery(snapshot);
        var (project, _, _, day, _, today, key, daysScopeKey) = request;
        var offset = _historyOffset;
        try
        {
            SyncBodyLayout();
            _historyPageSize = PageRows(_history);
            var hasCached = !forceRefresh && _historyBuffer.TryRead(key, offset, _historyPageSize, out var cachedSlice)
                && cachedSlice is not null
                && !cachedSlice.VerifyStale
                && (_historySnapshotVersion.Length == 0 || cachedSlice.VerifySnapshotVersion.Length == 0
                    || string.Equals(cachedSlice.VerifySnapshotVersion, _historySnapshotVersion, StringComparison.Ordinal));
            if (!hasCached)
            {
                if (!forceRefresh && _historyBuffer.TryReadDays(daysScopeKey, out var cachedDays))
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
                        _historyAttemptAt = NowUtc();
                    }
                    else
                    {
                        CancelPrefetch();
                        _historyRequest?.Cancel(); _historyRequest?.Dispose();
                        _historyRequest = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
                        _historyLoadKey = key; _historyLoadOffset = offset;
                        _historyLoadLimit = backgroundWarm && project == RouterMonitorClient.AllProjects
                            ? Math.Max(MaxPageRows, 2 * _historyPageSize) : RouterHistoryBuffer.Capacity;
                        _historyAttemptAt = NowUtc();
                        _historyLoad = ReadHistoryWindowAsync(snapshot, request, offset, _historyLoadLimit, _historyRequest.Token);
                    }
                }
                var page = await _historyLoad;
                if (generation != _generation || historyGeneration != _historyGeneration || IsDisposed) return;
                var actualSignature = ComputeReturnedHistorySignature(snapshot, page, out _);
                var returnedSnap = RouterJson.Text(page, "verifySnapshotVersion");
                if (returnedSnap.Length > 0 && _historySnapshotVersion.Length > 0
                    && !string.Equals(returnedSnap, _historySnapshotVersion, StringComparison.Ordinal))
                    _historyBuffer.Clear();
                _historyBuffer.Store(key, page, _historyLoadLimit, actualSignature, daysScopeKey);
                offset = Math.Max(RouterJson.Integer(page, "offset"), Math.Min(offset, RouterJson.Integer(page, "total")));
            }
            if (generation != _generation || historyGeneration != _historyGeneration || IsDisposed) return;
            if (!_historyBuffer.TryRead(key, offset, _historyPageSize, out var slice) || slice is null)
                throw new InvalidDataException("History window does not cover the requested page.");
            ApplyHistorySlice(snapshot, request, slice, Selected(_history));
        }
        catch (OperationCanceledException) when (_stop.IsCancellationRequested || generation != _generation || historyGeneration != _historyGeneration) { }
        catch (Exception e) when (Expected(e))
        {
            if (!IsDisposed && generation == _generation && historyGeneration == _historyGeneration)
            {
                var code = RecordReadFailure("history", project, e);
                _historySummary.Visible = true;
                _historySummary.ForeColor = UiTokens.Warning;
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

    // A presentation change needs a new slice, not a new aggregation or network read.
    private bool TryShowCachedPage()
    {
        if (_snapshot is not { } snapshot || _displayedHistoryKey is null || _historyLoad is { IsCompleted: false }
            || _historySummary.ForeColor == UiTokens.Warning) return false;
        var request = CurrentHistoryQuery(snapshot);
        if (_displayedHistoryKey != request.Key) return false;
        var size = PageRows(_history);
        if (!_historyBuffer.TryRead(request.Key, _historyOffset, size, out var slice)
            || slice is null || slice.CapturedAt != _historyReadAt) return false;
        _historyPageSize = size;
        PopulateHistoryRows(slice.Items, Selected(_history));
        _historyPage.Text = PageLabel(_historyOffset, _historyTotal, size);
        UpdateControls();
        return true;
    }

    private void ApplyHistorySlice(RouterSnapshot snapshot, HistoryQuery request, RouterHistorySlice slice, string selectedHistory)
    {
        var (project, kind, outcome, day, query, today, key, _) = request;
        var metadata = slice.Metadata; var total = slice.Total; _historyOffset = slice.Offset;
        _historyTotal = total;
        var actualSignature = ComputeReturnedHistorySignature(snapshot, metadata, out var historyLagging);
        _historySignature = actualSignature;
        _historySnapshotVersion = slice.VerifySnapshotVersion;
        _historyLagging = historyLagging;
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
        _historySummary.Visible = true;
        var historyStale = _historyLagging || RouterJson.Boolean(metadata, "verifyStale");
        _historySummary.ForeColor = historyStale ? UiTokens.Warning : UiTokens.Muted;
        var summaryBase = outcome != "failed" && failed > 0 ? $"{total:N0} 条  ·  {failed:N0} 失败" : $"{total:N0} 条";
        _historySummary.Text = historyStale ? summaryBase + " · 延迟" : summaryBase;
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

        _displayedHistoryKey = key;
        _committedHistoryMetrics = throughput;
        _committedHistoryMetricsTooltip = statistics;
        ApplyHistoryMetrics(throughput, statistics);
        var finalPageSize = PageRows(_history);
        if (finalPageSize != _historyPageSize)
        {
            if (finalPageSize < _historyPageSize)
                slice = slice with { Items = slice.Items.Take(finalPageSize).ToArray() };
            else if (_historyBuffer.TryRead(key, _historyOffset, finalPageSize, out var resizedSlice) && resizedSlice is not null)
                slice = resizedSlice;
            _historyPageSize = finalPageSize;
        }
        PopulateHistoryRows(slice.Items, selectedHistory);

        _historyPage.Text = PageLabel(_historyOffset, total, _historyPageSize);
        _history.EmptyTitle = _historyScope == RouterHistoryRangeKind.Today && kind == "all" && outcome == "finished" && string.IsNullOrWhiteSpace(query)
            ? "今日暂无已结束记录"
            : "没有匹配的记录";
        if (slice.Items.Count == 0) _history.Invalidate();
        _historySummary.AccessibleDescription = statistics;
        UpdateControls();
        StartSiblingPrefetch(snapshot, request, slice.Offset);
    }

    private void StartSiblingPrefetch(RouterSnapshot snapshot, HistoryQuery request, int offset)
    {
        var (project, kind, outcome, day, query, today, _, daysScopeKey) = request;
        if (!_observe || !_details || !Visible || IsDisposed || _controlling || offset != 0 || kind != "all" || outcome != "finished" || !string.IsNullOrEmpty(query)) return;
        var todayKey = today.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        if (day != "all" && day != todayKey) return;
        var siblingDay = day == "all" ? todayKey : "all";
        var siblingKey = HistoryKey(snapshot, project, kind, outcome, siblingDay, query);
        if (_historyBuffer.TryRead(siblingKey, 0, Math.Max(1, _historyPageSize), out _)) return;
        if (_prefetchLoad is { IsCompleted: false } && _prefetchKey == siblingKey) return;

        CancelPrefetch();
        var cts = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        var expectedSignature = ComputeHistorySignature(snapshot);
        var load = _client.HistoryPageAsync(snapshot, kind, outcome, siblingDay, query, 0, cts.Token, RouterHistoryBuffer.Capacity, _lastGoodSlotRegistry, _verifyConfiguredConfirmed);
        _prefetchRequest = cts;
        _prefetchLoad = load;
        _prefetchKey = siblingKey;
        _ = CompletePrefetchAsync(load, cts, snapshot.InstanceId, expectedSignature, siblingKey, daysScopeKey, _generation);
    }

    private async Task CompletePrefetchAsync(Task<JsonElement> load, CancellationTokenSource cts, string expectedInstanceId, string expectedSignature, string siblingKey, string daysScopeKey, int generation)
    {
        try
        {
            var page = await load;
            if (!IsDisposed && generation == _generation && ReferenceEquals(_prefetchLoad, load)
                && _snapshot is { } current && current.InstanceId == expectedInstanceId
                && ComputeHistorySignature(current) == expectedSignature)
            {
                var actualSignature = ComputeReturnedHistorySignature(current, page, out var lagging);
                if (!lagging)
                    _historyBuffer.Store(siblingKey, page, signature: actualSignature, daysKey: daysScopeKey);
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

    internal async Task PrimaryControlAsync(string action)
    {
        if (_snapshot is null || !RouterJson.IsHex(_primaryProjectKey, 64) || _primaryView.ValueKind != JsonValueKind.Object) return;
        var primaryRecovery = RouterJson.Field(RouterJson.Field(_primaryView, "resourceRecovery"), "primary");
        var targetSnapshot = _snapshot with { ProjectKey = _primaryProjectKey, View = _primaryView };
        await ControlAsync(targetSnapshot, RouterJson.Text(_primaryView, "requestId"),
            action == "stop" ? RouterJson.Text(primaryRecovery, "action") : action,
            nativeStop: action == "stop" ? RouterJson.Text(primaryRecovery, "nativeStop", "") : null,
            isPrimaryOverviewControl: true);
    }

    internal async Task CurrentControlAsync(string action)
    {
        if (_snapshot is null) return;
        var primary = RouterJson.Field(RouterJson.Field(_snapshot.View, "resourceRecovery"), "primary");
        await ControlAsync(_snapshot, RouterJson.Text(_snapshot.View, "requestId"),
            action == "stop" ? RouterJson.Text(primary, "action") : action,
            nativeStop: action == "stop" ? RouterJson.Text(primary, "nativeStop", "") : null);
    }

    internal Task QueueControlAsync(string action, int? direction)
    {
        if (Switching || _queueLoading || _queueVerifyStale || _instanceSyncPending || IsVerifyObservationStaleOrBlocked
            || _snapshot is null || !_queueReady || _queue.SelectedRows.Count == 0 || _queue.SelectedRows[0].Tag is not JsonElement row)
            return Task.CompletedTask;
        if (_project == RouterMonitorClient.AllProjects || VerifyQueue.IsPoolRow(row)) return Task.CompletedTask;
        var rank = RouterJson.Integer(row, "rank");
        return ControlAsync(_snapshot, RouterJson.Text(row, "id"), action, RouterJson.Text(row, "version"),
            direction == 1 ? 1 : direction == -1 ? rank - 1 : direction == 0 ? rank + 1 : null,
            queuedOnly: action == "cancel", isQueueControl: true);
    }

    private bool CanExecuteControl(
        RouterSnapshot targetSnapshot,
        string requestId,
        bool isPrimaryOverviewControl,
        bool isQueueControl,
        DateTimeOffset now,
        string? expectedQueueVersion = null)
    {
        if (!_available || _controlling || Switching || _instanceSyncPending) return false;
        if (_snapshot is not { } current) return false;
        if (!string.Equals(current.InstanceId, targetSnapshot.InstanceId, StringComparison.Ordinal)
            || !string.Equals(_negotiatedInstanceId, targetSnapshot.InstanceId, StringComparison.Ordinal))
            return false;
        if (!targetSnapshot.IsFresh(now) || !current.IsFresh(now)) return false;

        if (_verifySupport == VerifySupportState.Supported)
        {
            if (_verifyObservation is VerifyObservationState.Stale or VerifyObservationState.Unavailable or VerifyObservationState.Loading)
                return false;
            if (_lastGoodVerifyOverview is not null)
            {
                var liveVerify = VerifyQueue.EvaluateObservation(_lastGoodVerifyOverview, now);
                if (liveVerify is not (VerifyObservationState.Fresh or VerifyObservationState.Delayed))
                {
                    _verifyObservation = liveVerify;
                    return false;
                }
            }
        }

        if (isPrimaryOverviewControl)
        {
            return current.ProjectKey == RouterMonitorClient.AllProjects
                && string.Equals(_primaryProjectKey, targetSnapshot.ProjectKey, StringComparison.Ordinal)
                && _primaryView.ValueKind == JsonValueKind.Object
                && string.Equals(RouterJson.Text(_primaryView, "requestId"), requestId, StringComparison.Ordinal);
        }

        if (!string.Equals(current.ProjectKey, targetSnapshot.ProjectKey, StringComparison.Ordinal))
            return false;

        if (isQueueControl)
        {
            if (!_queueReady || _queueLoading || _queueVerifyStale
                || current.ProjectKey == RouterMonitorClient.AllProjects
                || _queue.SelectedRows.Count == 0
                || _queue.SelectedRows[0].Tag is not JsonElement selectedRow
                || VerifyQueue.IsPoolRow(selectedRow))
                return false;
            if (!string.Equals(RouterJson.Text(selectedRow, "id"), requestId, StringComparison.Ordinal))
                return false;
            var currentVersion = RouterJson.Text(selectedRow, "version");
            if (!string.IsNullOrEmpty(expectedQueueVersion) && !string.Equals(currentVersion, expectedQueueVersion, StringComparison.Ordinal))
                return false;
            return true;
        }

        return string.Equals(RouterJson.Text(current.View, "requestId"), requestId, StringComparison.Ordinal);
    }

    private async Task ControlAsync(RouterSnapshot snapshot, string requestId, string action, string? version = null,
        int? position = null, string? nativeStop = null, bool queuedOnly = false,
        bool isPrimaryOverviewControl = false, bool isQueueControl = false)
    {
        if (!CanExecuteControl(snapshot, requestId, isPrimaryOverviewControl, isQueueControl, NowUtc(), version)) return;
        if (action != "move" && action != "release")
        {
            _modal = true;
            try
            {
                var confirmed = ConfirmControlPrompt is { } prompt
                    ? prompt(requestId)
                    : MessageBox.Show(this, "只处理所选原请求；停止或取消回执不等于资源已释放。\n" + requestId,
                        "确认操作", MessageBoxButtons.OKCancel, MessageBoxIcon.Warning) == DialogResult.OK;
                if (!confirmed) return;
            }
            finally { _modal = false; }
        }
        // Re-verify live availability, instance/project/request/queue-version binding, and Verify freshness AFTER confirmation.
        var postConfirmNow = NowUtc();
        if (IsDisposed || !CanExecuteControl(snapshot, requestId, isPrimaryOverviewControl, isQueueControl, postConfirmNow, version))
        {
            if (!IsDisposed)
            {
                _notice.Text = "状态已变化或观测已过期，操作已取消；请刷新原请求。";
                if (_verifySupport == VerifySupportState.Supported) _verifyBoard.Update(ResolveVerifyBoardModel());
                if (_snapshot is { } current) ShowFreshness(current, current.IsFresh(postConfirmNow));
                UpdateControls();
            }
            return;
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

    private string ResolveProjectKey(RouterSnapshot snapshot, string projectPath, string slotId) =>
        _lastGoodSlotRegistry.ResolveProjectKeyForSlot(snapshot.Projects, slotId, projectPath);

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
