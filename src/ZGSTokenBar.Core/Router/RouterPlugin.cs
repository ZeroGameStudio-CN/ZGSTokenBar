using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Plugin.Router;

public sealed record RouterCardReading(bool Connected, MiniCardContribution? Card);

public sealed class RouterPlugin : IDisposable
{
    public const string Id = "zgstokenbar.monitor.router";
    private static readonly TimeSpan VerifyHoldWindow = TimeSpan.FromSeconds(60);
    private const int MaxVerifyTransientFailures = 2;

    private sealed record RetainedVerifySummary(
        string InstanceId,
        DateTimeOffset CapturedAt,
        string SlotsText,
        string SlotsStatus,
        int Queued,
        string? QueuedStatus,
        int Active,
        int Blocked);

    private readonly RouterMonitorClient _client;
    private readonly Func<DateTimeOffset> _clock;
    private bool _seen;
    private RetainedVerifySummary? _lastVerify;
    private int _verifyFailures;

    public RouterPlugin() : this(new RouterMonitorClient(), null) { }
    public RouterPlugin(RouterMonitorClient client, Func<DateTimeOffset>? clock = null)
    {
        _client = client;
        _clock = clock ?? (static () => DateTimeOffset.UtcNow);
    }

    public async ValueTask<RouterCardReading> RefreshAsync(CancellationToken cancellationToken)
    {
        string state, detail;
        string iconState = "offline";
        string project = "", phaseLabel = "状态未确认", elapsed = "";
        var waiting = 0;
        var connected = false;
        ContributionSummaryItem[] verifyItems = [];
        try
        {
            var snapshot = await _client.SnapshotAsync(cancellationToken: cancellationToken, aggregateQueuedCount: true);
            var now = _clock();
            _seen = true;
            if (_lastVerify is not null && (_lastVerify.InstanceId != snapshot.InstanceId || !snapshot.SupportsVerifyOverview))
            {
                _lastVerify = null;
                _verifyFailures = 0;
            }
            connected = snapshot.IsFresh(now);
            state = connected ? RouterJson.Text(snapshot.View, "headline") : "数据过期";
            detail = RouterJson.Text(snapshot.View, "task");
            waiting = connected ? snapshot.QueuedCount : 0;
            var phase = RouterJson.Text(RouterJson.Field(snapshot.View, "currentExecution"), "phase");
            var window = RouterJson.Field(snapshot.View, "editorWindow");
            var hasWindow = RouterMonitorClient.HasActiveEditorWindow(snapshot.View);
            var windowPhase = hasWindow ? RouterJson.Text(window, "phase") : "";
            var windowManualPause = hasWindow && RouterJson.Boolean(window, "manualPause");
            project = snapshot.Projects.EnumerateArray().Where(row => RouterJson.Text(row, "key") == snapshot.ProjectKey)
                .Select(row => RouterJson.Text(row, "name")).FirstOrDefault() ?? "Router";
            iconState = !connected ? "offline" : phase switch
            {
                "blocked" => "attention",
                "settling" => "cleanup",
                "running" => RouterJson.Text(snapshot.View, "progressState") switch
                { "unconfirmed" => "unknown", "native_error" => "attention", _ => "running" },
                _ when hasWindow => windowPhase == "blocked" ? "attention"
                    : windowManualPause ? "waiting"
                    : windowPhase == "running" ? "running" : "waiting",
                _ => waiting > 0 || RouterJson.Field(snapshot.View, "waitingForEditor").ValueKind == System.Text.Json.JsonValueKind.Object ? "waiting" : "idle",
            };
            phaseLabel = !connected ? "状态未确认" : hasWindow && string.IsNullOrEmpty(phase)
                ? windowPhase == "blocked" ? "窗口待处理"
                    : windowManualPause ? "维护暂停"
                    : windowPhase == "running" ? "外部窗口" : "窗口准备"
                : iconState switch
                {
                    "cleanup" => "清理", "attention" => phase == "blocked" ? "待处理" : "有错误", "waiting" => "等待", "idle" => "空闲", "unknown" => "进度未确认",
                    _ => RouterJson.Text(RouterJson.Field(snapshot.View, "currentExecution"), "kind") switch
                    { "compile" => "编译", "test" => "测试", _ => "脚本" },
                };
            if (connected && (RouterJson.Field(snapshot.View, "currentExecution").ValueKind == System.Text.Json.JsonValueKind.Object || hasWindow))
                elapsed = RouterJson.Text(snapshot.View, "elapsed");

            if (snapshot.SupportsVerifyOverview)
            {
                var outcome = snapshot.EffectiveVerifyOutcome;
                if (outcome == VerifyFetchOutcome.NotConfigured && _lastVerify is null)
                {
                    // Direct-only host without Verify configured yet: omit Verify summary cleanly.
                }
                else
                {
                    var verifyState = outcome == VerifyFetchOutcome.Ok
                        ? VerifyQueue.EvaluateObservation(snapshot.VerifyOverview, now)
                        : VerifyObservationState.Unavailable;
                    if (verifyState is VerifyObservationState.Fresh or VerifyObservationState.Delayed
                        && snapshot.VerifyOverview is { ValueKind: System.Text.Json.JsonValueKind.Object } verify)
                    {
                        var slots = RouterJson.Rows(verify, "slots")
                            .Where(slot => !string.Equals(RouterJson.Text(slot, "state"), "offline", StringComparison.OrdinalIgnoreCase))
                            .ToArray();
                        var standbyCount = slots.Count(VerifyQueue.IsStandbySlot);
                        var cleanCount = slots.Count(slot => RouterJson.Text(slot, "state") == "clean" && !VerifyQueue.IsStandbySlot(slot));
                        var leasedCount = slots.Count(slot => RouterJson.Text(slot, "state") is "leased" or "reclaiming");
                        var dirtyCount = slots.Count(slot => RouterJson.Text(slot, "state") == "dirty_blocked");
                        var counts = RouterJson.Field(verify, "counts");
                        var vQueued = RouterJson.Integer(counts, "queued");
                        var pool = VerifyPoolStatus.Read(verify, now);
                        var vActive = pool.Running;
                        var vBlocked = pool.BlockedSlots;
                        var hotTotal = Math.Max(cleanCount, slots.Length - standbyCount);
                        var parts = new List<string>(5) { $"{cleanCount}/{hotTotal} 就绪" };
                        if (leasedCount > 0) parts.Add($"{leasedCount} 验证");
                        if (dirtyCount > 0) parts.Add($"{dirtyCount} 待清");
                        if (pool.Limit > 0) parts.Add($"上限 {pool.Limit}");
                        if (standbyCount > 0 && leasedCount == 0 && dirtyCount == 0) parts.Add($"{standbyCount} 待机");
                        var baseText = string.Join(" · ", parts);
                        var displayText = verifyState == VerifyObservationState.Delayed ? baseText + " · 延迟" : baseText;
                        var slotsStatus = vBlocked > 0 ? "attention" : leasedCount > 0 ? "running" : cleanCount > 0 ? "idle" : "cleanup";
                        var queuedStatus = vBlocked > 0 ? "attention" : vActive > 0 ? "running" : null;
                        _lastVerify = new(snapshot.InstanceId, now, baseText, slotsStatus, vQueued, queuedStatus, vActive, vBlocked);
                        _verifyFailures = 0;

                        verifyItems =
                        [
                            new("router.verify.slots", new("text", Text: TruncateDisplay(displayText)),
                                verifyState == VerifyObservationState.Delayed ? "unknown" : slotsStatus),
                            new("router.verify.queued", new("integer", Integer: vQueued), queuedStatus),
                        ];
                        if (connected)
                        {
                            waiting += vQueued;
                            if (vBlocked > 0 && iconState == "idle")
                            {
                                iconState = "attention";
                                phaseLabel = $"验证阻塞 {vBlocked}";
                                state = phaseLabel;
                            }
                            else if (vActive > 0 && iconState == "idle")
                            {
                                iconState = "running";
                                phaseLabel = "验证中";
                                state = vActive > 1 ? $"验证中 ({vActive})" : "验证中";
                            }
                            else if (vQueued > 0 && iconState == "idle")
                            {
                                iconState = "waiting";
                                phaseLabel = "等待分槽";
                                state = "等待分槽";
                            }
                        }
                    }
                    else
                    {
                        _verifyFailures++;
                        verifyItems = RetainedVerifyItems(snapshot.InstanceId, now, stale: verifyState == VerifyObservationState.Stale);
                    }
                }
            }
            if (waiting > 0) state += $" · 等待 {waiting}";
        }
        catch (RouterMonitorHttpException error) when (error.IsLocalDataUnavailable)
        {
            _seen = true;
            state = "队列暂不可用";
            detail = error.UserMessage;
            iconState = "unknown";
            phaseLabel = "状态未确认";
            verifyItems = RetainedVerifyItemsOnPollFailure(_clock());
        }
        catch (RouterCompatibilityException error)
        {
            _seen = true;
            _lastVerify = null;
            _verifyFailures = 0;
            state = "接口待更新";
            detail = error.Message;
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            _seen = true;
            state = "响应超时";
            detail = "监视响应超时，原任务继续运行。";
            iconState = "unknown";
            phaseLabel = "状态未确认";
            verifyItems = RetainedVerifyItemsOnPollFailure(_clock());
        }
        catch (Exception error) when (!cancellationToken.IsCancellationRequested
            && error is HttpRequestException or IOException or System.Text.Json.JsonException or InvalidDataException)
        {
            state = "连接中断";
            detail = "状态未确认，原任务继续运行。";
            verifyItems = RetainedVerifyItemsOnPollFailure(_clock());
        }
        ContributionSummaryItem[] summary =
        [
            new("router.state", new("text", Text: TruncateDisplay(state)), iconState),
            new("router.task", new("text", Text: TruncateDisplay(detail))),
            new("router.queued", new("integer", Integer: waiting)),
            new("router.project", new("text", Text: TruncateDisplay(project))),
            new("router.phase", new("text", Text: TruncateDisplay(phaseLabel))),
            new("router.elapsed", new("text", Text: TruncateDisplay(elapsed))),
            .. verifyItems,
        ];
        var card = _seen
            ? new MiniCardContribution("card.router", Id, "router", ContributionKind.Metric, 0, "Router", "router.icon", "accent.router", summary)
            : null;
        return new(connected, card);
    }

    private ContributionSummaryItem[] RetainedVerifyItemsOnPollFailure(DateTimeOffset now)
    {
        if (_lastVerify is null) return [];
        _verifyFailures++;
        return RetainedVerifyItems(_lastVerify.InstanceId, now, stale: false);
    }

    private ContributionSummaryItem[] RetainedVerifyItems(string instanceId, DateTimeOffset now, bool stale)
    {
        if (_lastVerify is { } retained
            && retained.InstanceId == instanceId
            && now >= retained.CapturedAt
            && now - retained.CapturedAt <= VerifyHoldWindow
            && _verifyFailures <= MaxVerifyTransientFailures)
        {
            var suffix = stale ? " · 过期" : " · 延迟";
            return
            [
                new("router.verify.slots", new("text", Text: TruncateDisplay(retained.SlotsText + suffix)), "unknown"),
                new("router.verify.queued", new("integer", Integer: retained.Queued), "unknown"),
            ];
        }
        if (_lastVerify is not null && _lastVerify.InstanceId == instanceId)
        {
            return
            [
                new("router.verify.slots", new("text", Text: stale ? "验证池 · 过期" : "验证池 · 待确认"), "unknown"),
            ];
        }
        return [];
    }

    private static string TruncateDisplay(string value)
    {
        if (string.IsNullOrEmpty(value)) return value;
        var count = 0;
        var cutIndex = 0;
        var enumerator = value.EnumerateRunes();
        while (enumerator.MoveNext())
        {
            if (count == ZgsHostApi.MaximumDisplayCodePoints - 1)
            {
                if (enumerator.MoveNext()) return value[..cutIndex] + "…";
                return value;
            }
            cutIndex += enumerator.Current.Utf16SequenceLength;
            count++;
        }
        return value;
    }

    public void Dispose() => _client.Dispose();
}
