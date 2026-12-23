using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed record RouterVerifySubmissionView(
    string Id,
    string DisplayName,
    string Phase,
    string Outcome,
    string SlotId,
    int FileCount,
    int? BaseChangeset,
    int? LandedChangeset,
    double? StartedAt,
    double? FinishedAt,
    string Error,
    string ErrorCode,
    string Recovery,
    string RecoveryReason,
    string ConvergeState);

internal sealed record RouterVerifySlotView(
    string SlotId,
    string ShortLabel,
    string ProjectPath,
    string EditorMode,
    string State,
    int? LoadedChangeset,
    int PendingCount,
    int? EditorPid,
    string EditorModeActive,
    double? EditorRamMb,
    int EditorRunsSinceRestart,
    string LeaseSubmissionId,
    string LeaseOwnerLabel,
    string LastError,
    IReadOnlyList<string> DirtySample,
    RouterVerifySubmissionView? ActiveSubmission);

internal sealed record RouterVerifyOverviewModel(
    bool Available,
    int? DaemonPid,
    int Queued,
    int Active,
    int Blocked,
    int Completed,
    int Failed,
    int BranchLocks,
    IReadOnlyList<RouterVerifySlotView> Slots,
    IReadOnlyList<RouterVerifySubmissionView> ActiveSubmissions,
    IReadOnlyList<RouterVerifySubmissionView> QueuedSubmissions,
    IReadOnlyList<RouterVerifySubmissionView> RecentSubmissions)
{
    internal VerifyPoolStatus? Pool { get; init; }
    internal IReadOnlyList<RouterVerifySlotView> AllSlots { get; init; } = [];
    internal int OfflineStandbyCount { get; init; }
    internal VerifyObservationState ObservationState { get; init; } = VerifyObservationState.Unavailable;
    internal DateTimeOffset? ObservedAtUtc { get; init; }
    internal static readonly RouterVerifyOverviewModel Empty =
        new(false, null, 0, 0, 0, 0, 0, 0, [], [], [], []);

    internal static RouterVerifyOverviewModel Placeholder(VerifyObservationState state) =>
        Empty with { ObservationState = state };

    internal static RouterVerifyOverviewModel Parse(JsonElement? payload) =>
        Parse(payload, DateTimeOffset.UtcNow, allowStale: false);

    internal static RouterVerifyOverviewModel Parse(JsonElement? payload, DateTimeOffset now, bool allowStale)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root || !VerifyQueue.HasValidStructure(root))
            return Empty;
        var evaluation = VerifyQueue.EvaluateFreshness(root, now);
        if (!allowStale && evaluation.State is VerifyObservationState.Stale or VerifyObservationState.Unavailable)
            return Empty;

        var daemonPid = RouterJson.Number(root, "daemonPid") is { } dp ? (int)dp : (int?)null;
        var counts = RouterJson.Field(root, "counts");
        var pool = VerifyPoolStatus.Read(root);

        var activeSubs = RouterJson.Rows(root, "active")
            .Take(64)
            .Select(ParseSubmission)
            .Where(sub => sub.Id.Length > 0 || sub.DisplayName.Length > 0)
            .ToArray();
        var queuedSubs = RouterJson.Rows(root, "queued")
            .Take(6)
            .Select(ParseSubmission)
            .Where(sub => sub.Id.Length > 0 || sub.DisplayName.Length > 0)
            .ToArray();
        var recentSubs = RouterJson.Rows(root, "recent")
            .Take(6)
            .Select(ParseSubmission)
            .Where(sub => sub.Id.Length > 0 || sub.DisplayName.Length > 0)
            .ToArray();

        var activeById = new Dictionary<string, RouterVerifySubmissionView>(StringComparer.OrdinalIgnoreCase);
        var activeBySlot = new Dictionary<string, RouterVerifySubmissionView>(StringComparer.OrdinalIgnoreCase);
        foreach (var sub in activeSubs)
        {
            if (sub.Id.Length > 0) activeById.TryAdd(sub.Id, sub);
            if (sub.SlotId.Length > 0 && sub.Phase is not ("blocked_needs_operator" or "converging_primary"))
                activeBySlot.TryAdd(sub.SlotId, sub);
        }

        var slots = new List<RouterVerifySlotView>();
        foreach (var row in RouterJson.Rows(root, "slots"))
        {
            var slotId = RouterJson.Text(row, "slotId");
            if (slotId.Length == 0) continue;
            var dirtyObj = RouterJson.Field(row, "dirtySummary");
            var dirtySample = RouterJson.Rows(dirtyObj, "pending")
                .Concat(RouterJson.Rows(dirtyObj, "unexpected"))
                .Select(item => item.ValueKind == JsonValueKind.String
                    ? item.GetString() ?? ""
                    : RouterJson.Text(item, "relativePath"))
                .Where(text => text.Length > 0)
                .Take(6)
                .ToArray();
            var ownerObj = RouterJson.Field(row, "leaseOwner");
            var ownerParts = new[] { RouterJson.Text(ownerObj, "agent"), RouterJson.Text(ownerObj, "title") }
                .Where(text => text.Length > 0)
                .ToArray();
            var leaseId = RouterJson.Text(row, "leaseSubmissionId");
            RouterVerifySubmissionView? boundSub = null;
            if (leaseId.Length > 0 && activeById.TryGetValue(leaseId, out var byId))
                boundSub = byId;
            else if (leaseId.Length == 0 && RouterJson.Text(row, "state") is ("leased" or "reclaiming")
                && activeBySlot.TryGetValue(slotId, out var bySlot))
                boundSub = bySlot;

            var displayLabel = RouterJson.Text(row, "displayLabel");
            slots.Add(new(
                SlotId: slotId,
                ShortLabel: displayLabel.Length > 0 ? displayLabel : ShortSlotName(slotId),
                ProjectPath: RouterJson.Text(row, "projectPath"),
                EditorMode: RouterJson.Text(row, "editorMode"),
                State: RouterJson.Text(row, "state", "unknown"),
                LoadedChangeset: RouterJson.Number(row, "loadedChangeset") is { } cs ? (int)cs : null,
                PendingCount: RouterJson.Integer(row, "pendingCount"),
                EditorPid: RouterJson.Number(row, "editorPid") is { } pid ? (int)pid : null,
                EditorModeActive: RouterJson.Text(row, "editorModeActive"),
                EditorRamMb: RouterJson.Number(row, "editorRamMb"),
                EditorRunsSinceRestart: RouterJson.Integer(row, "editorRunsSinceRestart"),
                LeaseSubmissionId: leaseId,
                LeaseOwnerLabel: string.Join(" · ", ownerParts),
                LastError: RouterJson.Text(row, "lastError"),
                DirtySample: dirtySample,
                ActiveSubmission: boundSub));
        }

        slots.Sort((a, b) => StringComparer.OrdinalIgnoreCase.Compare(a.SlotId, b.SlotId));
        var offlineCount = slots.Count(sl => string.Equals(sl.State, "offline", StringComparison.OrdinalIgnoreCase));
        var visibleSlots = offlineCount > 0 && offlineCount < slots.Count
            ? slots.Where(sl => !string.Equals(sl.State, "offline", StringComparison.OrdinalIgnoreCase)).ToArray()
            : slots.ToArray();
        return new(
            Available: true,
            DaemonPid: daemonPid,
            Queued: RouterJson.Integer(counts, "queued"),
            Active: pool.Running,
            Blocked: pool.BlockedSlots,
            Completed: RouterJson.Integer(counts, "completed"),
            Failed: RouterJson.Integer(counts, "failed"),
            BranchLocks: RouterJson.Rows(root, "branchLocks").Count(),
            Slots: visibleSlots,
            ActiveSubmissions: activeSubs,
            QueuedSubmissions: queuedSubs,
            RecentSubmissions: recentSubs)
        {
            Pool = pool,
            AllSlots = slots,
            OfflineStandbyCount = offlineCount,
            ObservationState = evaluation.State,
            ObservedAtUtc = evaluation.ObservedAtUtc,
        };
    }

    internal static bool IsStandby(RouterVerifySlotView slot) =>
        VerifyQueue.IsStandbySlot(slot.State, slot.EditorMode, slot.EditorPid);

    internal static string ShortSlotName(string slotId)
    {
        if (slotId.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase) && slotId.Length > 11)
            return slotId[11..];
        var lastUnderscore = slotId.LastIndexOf('_');
        if (lastUnderscore >= 0 && lastUnderscore + 1 < slotId.Length && slotId.Length - lastUnderscore <= 5)
            return slotId[(lastUnderscore + 1)..];
        return slotId.Length > 6 ? slotId[..6] : slotId;
    }

    internal static string PhaseDisplay(string phase) => phase switch
    {
        "queued" => "排队中",
        "slot_assigned" => "已派槽",
        "syncing_head" => "同步主干",
        "staging_candidate" => "写入候选",
        "verifying" => "验测中",
        "awaiting_commit_gate" => "等签入锁",
        "fast_rebasing" => "自动追平",
        "committing" => "签入中",
        "reclaiming_slot" => "回收中",
        "converging_primary" => "收敛主区",
        "completed" => "已完成",
        "failed_reclaimed" => "验证失败",
        "cancelled" => "已取消",
        "blocked_needs_operator" => "需人工处理",
        _ => phase,
    };

    internal static string PillLabel(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" when IsStandby(slot) => $"{slot.ShortLabel} 待机",
        "clean" when slot.EditorModeActive is "batchmode" or "gui" => $"{slot.ShortLabel} 就绪",
        "clean" => $"{slot.ShortLabel} 空闲",
        "leased" when slot.ActiveSubmission?.Phase is "committing" or "converging_primary" => $"{slot.ShortLabel} 签入",
        "leased" when slot.ActiveSubmission?.Phase == "fast_rebasing" => $"{slot.ShortLabel} 追平",
        "leased" when slot.ActiveSubmission?.Phase == "awaiting_commit_gate" => $"{slot.ShortLabel} 待签",
        "leased" => $"{slot.ShortLabel} 验证",
        "reclaiming" => $"{slot.ShortLabel} 回收",
        "dirty_blocked" when slot.ActiveSubmission?.Recovery == "waiting" => $"{slot.ShortLabel} 等清场",
        "dirty_blocked" => $"{slot.ShortLabel} 待清",
        "offline" => $"{slot.ShortLabel} 离线",
        _ => $"{slot.ShortLabel} ?",
    };

    internal static string ModeDisplay(string editorMode) => editorMode switch
    {
        "batchmode" or "warm_batchmode" => "后台常驻",
        "on_demand_gui" => "按需界面",
        "gui" => "界面模式",
        _ => editorMode,
    };

    internal static string StateDisplay(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" when IsStandby(slot) => "待机（按需启动）",
        "clean" when slot.EditorModeActive is "batchmode" or "gui" => "就绪（热待命）",
        "clean" => "空闲",
        "leased" when slot.ActiveSubmission is { } sub => PhaseDisplay(sub.Phase),
        "leased" => "验证中",
        "reclaiming" => "回收清理中",
        "dirty_blocked" when slot.ActiveSubmission?.Recovery == "waiting" => "等待原编辑器清场确认",
        "dirty_blocked" => "已隔离，需人工复核",
        "offline" => "离线",
        _ => slot.State,
    };

    internal static Color PillAccent(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" when IsStandby(slot) => UiTokens.Muted,
        "clean" => UiTokens.Positive,
        "leased" when slot.ActiveSubmission?.Phase is "committing" or "converging_primary" => UiTokens.Accent,
        "leased" => UiTokens.Info,
        "reclaiming" => UiTokens.Warning,
        "dirty_blocked" => UiTokens.Negative,
        _ => UiTokens.Muted,
    };

    internal static string PathLeaf(string path)
    {
        var trimmed = path.TrimEnd('/', '\\');
        var leaf = Path.GetFileName(trimmed);
        return string.IsNullOrEmpty(leaf) ? path : leaf;
    }

    internal static string SlotTooltip(RouterVerifySlotView slot)
    {
        var baseline = slot.LoadedChangeset is { } cs ? $"  ·  cs:{cs}" : "";
        var heading = slot.ShortLabel.Length > 0 && !string.Equals(slot.ShortLabel, ShortSlotName(slot.SlotId), StringComparison.OrdinalIgnoreCase)
            ? $"{slot.ShortLabel} ({slot.SlotId})"
            : slot.SlotId;
        var title = $"{heading}  ·  {StateDisplay(slot)}{baseline}";
        if (slot.State is "dirty_blocked" or "offline")
        {
            var sample = slot.DirtySample.FirstOrDefault();
            var reason = slot.ActiveSubmission?.RecoveryReason;
            return string.Join(Environment.NewLine, new[] { title, string.IsNullOrWhiteSpace(reason) ? slot.LastError : reason,
                sample is null ? "" : $"未清变更 {slot.PendingCount} 项  ·  {PathLeaf(sample)}" }.Where(s => s.Length > 0));
        }
        if (slot.ActiveSubmission is { } task)
        {
            var owner = slot.LeaseOwnerLabel.Split(" · ", 2)[0];
            var by = owner.Length == 0 ? "" : $"  ·  {owner}";
            return $"{title}{Environment.NewLine}当前任务：{task.DisplayName}{Environment.NewLine}{task.FileCount} 个文件{by}";
        }
        return $"{title}{Environment.NewLine}{ModeDisplay(slot.EditorMode)}  ·  {slot.PendingCount} 项改动";
    }

    internal string SummaryTooltip()
    {
        if (!Available)
        {
            return ObservationState == VerifyObservationState.Loading
                ? "验证池正在同步槽位状态…"
                : "验证池状态暂不可用，等待重新同步";
        }
        var cold = OfflineStandbyCount > 0 ? $" · 冷备 {OfflineStandbyCount}" : "";
        var statusPrefix = ObservationState switch
        {
            VerifyObservationState.Stale => "[数据已过期 · 只读] ",
            VerifyObservationState.Unavailable => "[暂不可用 · 保留上次状态] ",
            VerifyObservationState.Delayed => "[更新延迟] ",
            _ => "",
        };
        var lines = new List<string> { $"{statusPrefix}排队 {Queued} · 执行 {Active} · 阻塞 {Blocked} · 完成 {Completed} · 失败 {Failed}{cold}" };
        if (Pool is { Limit: > 0 } pool)
        {
            var cpu = pool.CpuPercent is { } load ? $" · CPU {load:0}%" : "";
            var memory = pool.AvailableMb is { } mb ? $" · 可用 {mb / 1024.0:0.0} GB" : "";
            lines.Add($"并发上限 {pool.Limit} · 测试上限 {pool.TestLimit} · {pool.PressureLabel}{cpu}{memory}");
            if (pool.GateWaiting > 0 || pool.CleanupWaiting > 0 || BranchLocks > 0)
                lines.Add($"待签入 {pool.GateWaiting} · 等清场 {pool.CleanupWaiting} · 分支锁 {BranchLocks}");
            else if (QueuedSubmissions.FirstOrDefault() is { } next)
                lines.Add($"下一项  {next.DisplayName}");
            else if (RecentSubmissions.FirstOrDefault() is { } latest)
                lines.Add(FormatRecentLine(latest, AllSlots.Count > 0 ? AllSlots : Slots));
            return string.Join(Environment.NewLine, lines);
        }
        if (QueuedSubmissions.FirstOrDefault() is { } queued) lines.Add($"下一项  {queued.DisplayName}");
        if (RecentSubmissions.FirstOrDefault() is { } recent) lines.Add(FormatRecentLine(recent, AllSlots.Count > 0 ? AllSlots : Slots));
        return string.Join(Environment.NewLine, lines);
    }

    internal string AccessibleSummary()
    {
        if (!Available)
        {
            return ObservationState == VerifyObservationState.Loading
                ? "验证池 · 正在同步"
                : "验证池 · 暂不可用";
        }
        var ready = Slots.Count(slot => slot.State == "clean" && !IsStandby(slot));
        var standby = Slots.Count(IsStandby);
        var leased = Slots.Count(slot => slot.State is "leased" or "reclaiming");
        var dirty = Slots.Count(slot => slot.State == "dirty_blocked");
        var hotTotal = Math.Max(ready, Slots.Count - standby);
        var standbyPart = standby > 0 ? $" · {standby} 待机" : "";
        var offlinePart = OfflineStandbyCount > 0 ? $" · {OfflineStandbyCount} 冷备" : "";
        var limits = Pool is { Limit: > 0 } pool ? $" · 上限 {pool.Limit} · {pool.PressureLabel} · 待签 {pool.GateWaiting} · 等清场 {pool.CleanupWaiting}" : "";
        var stateSuffix = ObservationState switch
        {
            VerifyObservationState.Stale => " · 数据已过期",
            VerifyObservationState.Delayed => " · 更新延迟",
            VerifyObservationState.Unavailable => " · 暂不可用",
            _ => "",
        };
        return $"验证池 {ready}/{hotTotal} 就绪{standbyPart}{offlinePart} · {leased} 验证 · {dirty} 待清 · 排队 {Queued} · 阻塞 {Blocked} · 完成 {Completed}{limits}{stateSuffix}";
    }

    private static RouterVerifySubmissionView ParseSubmission(JsonElement item)
    {
        var id = RouterJson.Text(item, "id");
        var name = RouterJson.Text(item, "displayName");
        if (name.Length == 0)
            name = id.Length > 8 ? id[..8] : id;
        return new(
            Id: id,
            DisplayName: name,
            Phase: RouterJson.Text(item, "phase"),
            Outcome: RouterJson.Text(item, "outcome"),
            SlotId: RouterJson.Text(item, "slotId"),
            FileCount: RouterJson.Integer(item, "fileCount"),
            BaseChangeset: RouterJson.Number(item, "baseChangeset") is { } bcs ? (int)bcs : null,
            LandedChangeset: RouterJson.Number(item, "landedChangeset") is { } lcs ? (int)lcs : null,
            StartedAt: RouterJson.Number(item, "startedAt"),
            FinishedAt: RouterJson.Number(item, "finishedAt"),
            Error: RouterJson.Text(item, "error"),
            ErrorCode: RouterJson.Text(item, "errorCode"),
            Recovery: RouterJson.Text(item, "cleanupRecovery"),
            RecoveryReason: RouterJson.Text(item, "cleanupReason"),
            ConvergeState: RouterJson.Text(item, "convergeState"));
    }

    private static string FormatRecentLine(RouterVerifySubmissionView sub, IReadOnlyList<RouterVerifySlotView>? slots = null)
    {
        var icon = sub.Phase == "completed" ? "✓"
            : sub.Phase == "cancelled" ? "–"
            : "✗";
        var parts = new List<string>();
        if (sub.Phase == "completed")
            parts.Add(sub.LandedChangeset is { } cs ? $"cs:{cs.ToString(CultureInfo.InvariantCulture)}" : "仅验");
        else
            parts.Add(PhaseDisplay(sub.Phase));
        if (sub.SlotId.Length > 0)
        {
            var matched = slots?.FirstOrDefault(sl => string.Equals(sl.SlotId, sub.SlotId, StringComparison.OrdinalIgnoreCase));
            parts.Add(matched is not null && matched.ShortLabel.Length > 0 ? matched.ShortLabel : ShortSlotName(sub.SlotId));
        }
        if (sub.ConvergeState == "completed_catchup_skipped") parts.Add("主区未追平");
        if (sub.Recovery == "recovered") parts.Add("已自动回收");
        if (sub.StartedAt is { } s && sub.FinishedAt is { } f && f >= s)
            parts.Add(FormatDuration((int)Math.Round(f - s)));
        return $"{icon} {sub.DisplayName}（{string.Join(" · ", parts)}）";
    }

    internal static string FormatElapsed(double? startedAt, DateTimeOffset now)
    {
        if (startedAt is not { } start || start <= 0) return "";
        var seconds = (int)Math.Max(0, Math.Round(now.ToUnixTimeSeconds() - start));
        return FormatDuration(seconds);
    }

    internal static string FormatDuration(int totalSeconds)
    {
        var time = TimeSpan.FromSeconds(totalSeconds);
        return totalSeconds < 3600 ? $"{time.Minutes}:{time.Seconds:00}"
            : $"{totalSeconds / 3600}:{time.Minutes:00}:{time.Seconds:00}";
    }
}
