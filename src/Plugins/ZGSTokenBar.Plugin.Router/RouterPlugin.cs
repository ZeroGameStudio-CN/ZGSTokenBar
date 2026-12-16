using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Plugin.Router;

public sealed class RouterPlugin : BuiltinPluginBase, IDataSource
{
    public const string Id = "zgstokenbar.monitor.router";
    private readonly RouterMonitorClient _client;
    private bool _seen;
    public RouterPlugin() : this(new RouterMonitorClient()) { }
    public RouterPlugin(RouterMonitorClient client) => _client = client;
    public override PluginManifest Manifest => new(1, Id, "1.0.0", 1, 0, PluginRuntime.Builtin,
        false, "router", ["router-monitor", "details"], false, 50, []) { DisplayName = "Router" };

    public async ValueTask<PluginDataSnapshot> RefreshAsync(PluginRefreshContext context, CancellationToken cancellationToken)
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
            _seen = true;
            connected = snapshot.IsFresh(DateTimeOffset.UtcNow);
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
            if (connected && snapshot.VerifyOverview is { ValueKind: System.Text.Json.JsonValueKind.Object } verify
                && VerifyQueue.Available(verify, DateTimeOffset.UtcNow))
            {
                var slots = RouterJson.Rows(verify, "slots").ToArray();
                static bool IsStandbySlot(System.Text.Json.JsonElement slot) =>
                    RouterJson.Text(slot, "state") == "clean"
                    && RouterJson.Text(slot, "editorMode") == "on_demand_gui"
                    && RouterJson.Number(slot, "editorPid") is null;
                var standbyCount = slots.Count(IsStandbySlot);
                var cleanCount = slots.Count(slot => RouterJson.Text(slot, "state") == "clean" && !IsStandbySlot(slot));
                var leasedCount = slots.Count(slot => RouterJson.Text(slot, "state") is "leased" or "reclaiming");
                var dirtyCount = slots.Count(slot => RouterJson.Text(slot, "state") == "dirty_blocked");
                var counts = RouterJson.Field(verify, "counts");
                var vQueued = RouterJson.Integer(counts, "queued");
                waiting += vQueued;
                var pool = VerifyPoolStatus.Read(verify);
                var vActive = pool.Running;
                var vBlocked = pool.BlockedSlots;
                var hotTotal = Math.Max(cleanCount, slots.Length - standbyCount);
                var parts = new List<string>(4) { $"{cleanCount}/{hotTotal} 就绪" };
                if (leasedCount > 0) parts.Add($"{leasedCount} 验证");
                if (dirtyCount > 0) parts.Add($"{dirtyCount} 待清");
                if (pool.Limit > 0) parts.Add($"上限 {pool.Limit}");
                if (standbyCount > 0 && leasedCount == 0 && dirtyCount == 0) parts.Add($"{standbyCount} 待机");
                verifyItems =
                [
                    new("router.verify.slots", new("text", Text: string.Join(" · ", parts)), vBlocked > 0 ? "attention" : leasedCount > 0 ? "running" : cleanCount > 0 ? "idle" : "cleanup"),
                    new("router.verify.queued", new("integer", Integer: vQueued), vBlocked > 0 ? "attention" : vActive > 0 ? "running" : null),
                ];
                if (vBlocked > 0 && iconState == "idle")
                {
                    iconState = "attention";
                    phaseLabel = $"验证阻塞 {vBlocked}";
                    state = phaseLabel;
                }
                else if (vQueued > 0 && iconState == "idle")
                {
                    iconState = "waiting";
                    phaseLabel = "等待分槽";
                    state = "等待分槽";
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
        }
        catch (RouterCompatibilityException error) { _seen = true; state = "接口待更新"; detail = error.Message; }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        { _seen = true; state = "响应超时"; detail = "监视响应超时，原任务继续运行。"; iconState = "unknown"; phaseLabel = "状态未确认"; }
        catch (Exception error) when (!cancellationToken.IsCancellationRequested
            && error is HttpRequestException or IOException or System.Text.Json.JsonException or InvalidDataException)
        { state = "连接中断"; detail = "状态未确认，原任务继续运行。"; }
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
        return new(Id, context.Now, new(connected ? PluginHealthCode.Current : PluginHealthCode.Unavailable,
            connected, true, context.Now, connected ? "router.current" : "router.unavailable"),
            _seen ? [new("card.router", Id, "router", ContributionKind.Metric, 0, "Router", "router.icon", "accent.router", summary)] : [],
            []);
    }

    private static string TruncateDisplay(string value)
    {
        if (string.IsNullOrEmpty(value)) return value;
        var count = 0;
        var cutIndex = 0;
        var enumerator = value.EnumerateRunes();
        while (enumerator.MoveNext())
        {
            if (count == PluginValidation.MaximumDisplayCodePoints - 1)
            {
                if (enumerator.MoveNext()) return value[..cutIndex] + "…";
                return value;
            }
            cutIndex += enumerator.Current.Utf16SequenceLength;
            count++;
        }
        return value;
    }

    public override async ValueTask DisposeAsync() { _client.Dispose(); await base.DisposeAsync(); }
}
