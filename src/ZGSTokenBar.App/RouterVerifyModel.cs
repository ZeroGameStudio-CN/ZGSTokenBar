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
    string ErrorCode);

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

internal sealed record RouterRecentItem(
    string Id,
    string Title,
    string Icon,
    Color Accent,
    string TagText,
    Color TagColor,
    string SourceTag,
    string DurationText,
    string Tooltip);

internal sealed record RouterSlotDrawerFields(
    string LeftKey,
    string LeftValue,
    string RightKey,
    string RightValue,
    string DetailKey,
    string DetailValue,
    Color DetailColor,
    string FooterText);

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
    internal static readonly RouterVerifyOverviewModel Empty =
        new(false, null, 0, 0, 0, 0, 0, 0, [], [], [], []);

    internal static RouterVerifyOverviewModel Parse(JsonElement? payload)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root || !RouterJson.Boolean(root, "available"))
            return Empty;

        var daemonPid = RouterJson.Number(root, "daemonPid") is { } dp ? (int)dp : (int?)null;
        var counts = RouterJson.Field(root, "counts");

        var activeSubs = RouterJson.Rows(root, "active")
            .Take(8)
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
            if (sub.SlotId.Length > 0) activeBySlot.TryAdd(sub.SlotId, sub);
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
            else if (activeBySlot.TryGetValue(slotId, out var bySlot))
                boundSub = bySlot;

            slots.Add(new(
                SlotId: slotId,
                ShortLabel: ShortSlotName(slotId),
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

        return new(
            Available: true,
            DaemonPid: daemonPid,
            Queued: RouterJson.Integer(counts, "queued"),
            Active: RouterJson.Integer(counts, "active"),
            Blocked: RouterJson.Integer(counts, "blocked"),
            Completed: RouterJson.Integer(counts, "completed"),
            Failed: RouterJson.Integer(counts, "failed"),
            BranchLocks: RouterJson.Rows(root, "branchLocks").Count(),
            Slots: slots,
            ActiveSubmissions: activeSubs,
            QueuedSubmissions: queuedSubs,
            RecentSubmissions: recentSubs);
    }

    internal static bool IsStandby(RouterVerifySlotView slot) =>
        slot.State == "clean" && slot.EditorMode == "on_demand_gui" && slot.EditorPid is null;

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
        "clean" when slot.EditorModeActive == "batchmode" => $"{slot.ShortLabel} 就绪",
        "clean" => $"{slot.ShortLabel} 空闲",
        "leased" when slot.ActiveSubmission?.Phase is "committing" or "converging_primary" => $"{slot.ShortLabel} 签入",
        "leased" when slot.ActiveSubmission?.Phase == "fast_rebasing" => $"{slot.ShortLabel} 追平",
        "leased" => $"{slot.ShortLabel} 验证",
        "reclaiming" => $"{slot.ShortLabel} 回收",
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
        "clean" when slot.EditorModeActive == "batchmode" => "就绪（热待命）",
        "clean" => "空闲",
        "leased" when slot.ActiveSubmission is { } sub => PhaseDisplay(sub.Phase),
        "leased" => "验证中",
        "reclaiming" => "回收清理中",
        "dirty_blocked" => "待清（有未预期改动，已拦截保护）",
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

    internal static (string Primary, string Secondary, Color PrimaryColor, Color SecondaryColor) SlotInlineSummary(RouterVerifySlotView slot)
    {
        switch (slot.State)
        {
            case "leased" when slot.ActiveSubmission is { } sub:
                return (sub.DisplayName, $"{PhaseDisplay(sub.Phase)} · {sub.FileCount} 文件", UiTokens.TextStrong, PillAccent(slot));
            case "leased":
                return (
                    slot.LeaseOwnerLabel.Length > 0 ? slot.LeaseOwnerLabel : "槽位租用中",
                    slot.LeaseSubmissionId.Length > 0
                        ? "租约 " + slot.LeaseSubmissionId[..Math.Min(8, slot.LeaseSubmissionId.Length)]
                        : "执行中",
                    UiTokens.TextStrong,
                    UiTokens.Info);
            case "reclaiming":
                return (
                    "清理回收工作区中",
                    slot.LoadedChangeset is { } rcs ? $"cs:{rcs.ToString(CultureInfo.InvariantCulture)}" : "回收中",
                    UiTokens.Warning,
                    UiTokens.TextSecondary);
            case "dirty_blocked":
                if (slot.DirtySample.Count > 0)
                {
                    var leaf = PathLeaf(slot.DirtySample[0]);
                    var count = Math.Max(slot.PendingCount, slot.DirtySample.Count);
                    return (
                        count > 1 ? $"{leaf} 等 {count} 项未清" : $"{leaf} 未清",
                        "已拦截保护",
                        UiTokens.TextStrong,
                        UiTokens.Negative);
                }
                return (
                    slot.PendingCount > 0 ? $"{slot.PendingCount} 项未清改动" : "存在未预期改动",
                    "已拦截保护",
                    UiTokens.TextStrong,
                    UiTokens.Negative);
            case "clean" when IsStandby(slot):
                return ("按需待机", "未启动 Editor", UiTokens.TextSecondary, UiTokens.Muted);
            case "clean":
            {
                var ram = slot.EditorRamMb is { } mb ? $"{mb / 1024d:0.0} GB" : "";
                var runs = slot.EditorPid is not null ? $"已跑 {slot.EditorRunsSinceRestart} 轮" : "";
                var detail = string.Join(" · ", new[] { ram, runs }.Where(t => t.Length > 0));
                if (detail.Length == 0) detail = ModeDisplay(slot.EditorMode);
                return (
                    slot.EditorModeActive == "batchmode" ? "热待命 · 后台常驻" : "空闲待命",
                    detail,
                    UiTokens.Text,
                    UiTokens.Muted);
            }
            case "offline":
                return ("槽位离线", slot.LastError.Length > 0 ? slot.LastError : "未就绪", UiTokens.Muted, UiTokens.Muted);
            default:
                return (slot.State, ModeDisplay(slot.EditorMode), UiTokens.TextSecondary, UiTokens.Muted);
        }
    }

    internal static (string Text, Color Color) SlotRightMetric(RouterVerifySlotView slot, DateTimeOffset now)
    {
        if (slot.ActiveSubmission is { } sub)
        {
            var elapsed = FormatElapsed(sub.StartedAt, now);
            if (elapsed.Length > 0) return (elapsed, UiTokens.Info);
        }
        if (slot.LoadedChangeset is { } cs)
            return ($"cs:{cs.ToString(CultureInfo.InvariantCulture)}", UiTokens.Muted);
        return ("—", UiTokens.Muted);
    }

    internal static string EditorLine(RouterVerifySlotView slot)
    {
        if (slot.EditorPid is { } pid)
        {
            var ram = slot.EditorRamMb is { } mb ? $" · {mb / 1024d:0.0} GB" : "";
            var mode = slot.EditorModeActive.Length > 0 ? slot.EditorModeActive : "running";
            return $"PID {pid}（{mode}{ram} · {slot.EditorRunsSinceRestart} 轮）";
        }
        return slot.EditorMode == "on_demand_gui" ? "按需待机（未启动）" : "未运行";
    }

    internal static RouterSlotDrawerFields SlotDrawerFields(RouterVerifySlotView slot, DateTimeOffset now)
    {
        var csText = slot.LoadedChangeset is { } cs ? "cs:" + cs.ToString(CultureInfo.InvariantCulture) : "—";
        var leftVal = $"{csText}  ·  {slot.PendingCount} pending";
        var rightVal = $"{ModeDisplay(slot.EditorMode)}  ·  {EditorLine(slot)}";

        string detailKey;
        string detailVal;
        Color detailColor;
        string footer;

        if (slot.ActiveSubmission is { } sub)
        {
            var parts = new List<string> { PhaseDisplay(sub.Phase), $"{sub.FileCount} 文件" };
            var elapsed = FormatElapsed(sub.StartedAt, now);
            if (elapsed.Length > 0) parts.Add("耗时 " + elapsed);
            if (slot.LeaseOwnerLabel.Length > 0) parts.Add(slot.LeaseOwnerLabel);
            detailKey = "任务";
            detailVal = $"{sub.DisplayName}（{string.Join(" · ", parts)}）";
            detailColor = UiTokens.TextStrong;
            footer = slot.LastError.Length > 0 ? "备注：" + slot.LastError : slot.SlotId;
        }
        else if (slot.DirtySample.Count > 0)
        {
            var sample = string.Join("，", slot.DirtySample.Take(4).Select(PathLeaf));
            var suffix = slot.PendingCount > slot.DirtySample.Count ? $" 等 {slot.PendingCount} 项" : "";
            detailKey = "未清";
            detailVal = $"{sample}{suffix}";
            detailColor = UiTokens.Warning;
            footer = slot.LastError.Length > 0 ? slot.LastError : slot.SlotId;
        }
        else
        {
            detailKey = slot.LastError.Length > 0 ? "备注" : "目录";
            detailVal = slot.LastError.Length > 0
                ? slot.LastError
                : (slot.ProjectPath.Length > 0 ? slot.ProjectPath : StateDisplay(slot));
            detailColor = slot.LastError.Length > 0 ? UiTokens.Warning : UiTokens.TextSecondary;
            footer = $"{slot.SlotId}  ·  {StateDisplay(slot)}";
        }

        return new("基线", leftVal, "运行", rightVal, detailKey, detailVal, detailColor, footer);
    }

    internal static RouterRecentItem ToRecentItem(RouterVerifySubmissionView sub)
    {
        var isOk = sub.Phase == "completed";
        var isCancelled = sub.Phase == "cancelled";
        var icon = isOk ? "✓" : isCancelled ? "–" : "✗";
        var accent = isOk ? UiTokens.Positive : isCancelled ? UiTokens.Muted : UiTokens.Negative;
        string tagText;
        Color tagColor;
        if (isOk)
        {
            if (sub.LandedChangeset is { } cs)
            {
                tagText = $"cs:{cs.ToString(CultureInfo.InvariantCulture)}";
                tagColor = UiTokens.Positive;
            }
            else
            {
                tagText = "仅验";
                tagColor = UiTokens.Info;
            }
        }
        else
        {
            tagText = PhaseDisplay(sub.Phase);
            tagColor = isCancelled ? UiTokens.Muted : UiTokens.Negative;
        }
        var slotTag = sub.SlotId.Length > 0 ? ShortSlotName(sub.SlotId) : "";
        var duration = sub.StartedAt is { } s && sub.FinishedAt is { } f && f >= s
            ? FormatDuration((int)Math.Round(f - s))
            : "—";
        var tipLines = new List<string>
        {
            $"{icon} {sub.DisplayName}",
            $"状态：{PhaseDisplay(sub.Phase)}  ·  {sub.FileCount} 文件{(slotTag.Length > 0 ? $"  ·  槽位 {sub.SlotId}" : "")}",
        };
        if (sub.BaseChangeset is { } bcs || sub.LandedChangeset is { } lcs)
        {
            var basePart = sub.BaseChangeset is { } b ? $"cs:{b}" : "—";
            var landPart = sub.LandedChangeset is { } l ? $"cs:{l}" : "未签入";
            tipLines.Add($"变更集：{basePart} → {landPart}");
        }
        if (duration != "—") tipLines.Add($"耗时：{duration}");
        if (sub.Error.Length > 0) tipLines.Add($"原因：{sub.Error}");
        return new(sub.Id, sub.DisplayName, icon, accent, tagText, tagColor, slotTag, duration, string.Join(Environment.NewLine, tipLines));
    }

    internal static string SlotTooltip(RouterVerifySlotView slot, DateTimeOffset? now = null)
    {
        var clock = now ?? DateTimeOffset.UtcNow;
        var lines = new List<string>
        {
            $"{slot.SlotId}  ·  {ModeDisplay(slot.EditorMode)}  ·  {StateDisplay(slot)}",
            $"基线 {(slot.LoadedChangeset is { } cs ? "cs:" + cs.ToString(CultureInfo.InvariantCulture) : "—")}  ·  {slot.PendingCount} pending",
        };
        if (slot.ActiveSubmission is { } sub)
        {
            var meta = new List<string> { PhaseDisplay(sub.Phase), $"{sub.FileCount} 文件" };
            var elapsed = FormatElapsed(sub.StartedAt, clock);
            if (elapsed.Length > 0) meta.Add($"已耗时 {elapsed}");
            if (slot.LeaseOwnerLabel.Length > 0) meta.Add(slot.LeaseOwnerLabel);
            lines.Add($"当前任务：{sub.DisplayName}（{string.Join(" · ", meta)}）");
        }
        else if (slot.LeaseSubmissionId.Length > 0)
        {
            var who = slot.LeaseOwnerLabel.Length > 0 ? $"（{slot.LeaseOwnerLabel}）" : "";
            lines.Add($"租约 {slot.LeaseSubmissionId[..Math.Min(8, slot.LeaseSubmissionId.Length)]}{who}");
        }
        lines.Add("Editor " + EditorLine(slot));
        if (slot.DirtySample.Count > 0)
            lines.Add("未清变更样例：" + string.Join("，", slot.DirtySample.Select(PathLeaf)));
        if (slot.LastError.Length > 0)
            lines.Add("备注：" + slot.LastError);
        lines.Add("点击就地展开/收起槽位详情");
        return string.Join(Environment.NewLine, lines);
    }

    internal string SummaryTooltip(DateTimeOffset? now = null)
    {
        var clock = now ?? DateTimeOffset.UtcNow;
        var lines = new List<string>
        {
            DaemonPid is { } pid ? $"Verify/Submit Router（守护 PID {pid}）" : "Verify/Submit Router（守护未报活）",
            $"排队 {Queued} · 执行 {Active} · 阻塞 {Blocked} · 完成 {Completed} · 失败 {Failed}",
        };
        if (BranchLocks > 0) lines.Add($"分支串行签入锁占用：{BranchLocks}");
        if (ActiveSubmissions.Count > 0)
        {
            lines.Add("");
            lines.Add("进行/阻塞中：");
            foreach (var sub in ActiveSubmissions.Take(5))
                lines.Add(FormatActiveLine(sub, clock));
        }
        if (QueuedSubmissions.Count > 0)
        {
            lines.Add("");
            lines.Add("排队中：");
            foreach (var sub in QueuedSubmissions.Take(5))
                lines.Add(FormatQueuedLine(sub));
        }
        if (RecentSubmissions.Count > 0)
        {
            lines.Add("");
            lines.Add("近期记录：");
            foreach (var sub in RecentSubmissions.Take(5))
                lines.Add(FormatRecentLine(sub));
        }
        return string.Join(Environment.NewLine, lines);
    }

    internal string AccessibleSummary()
    {
        if (!Available) return "";
        var ready = Slots.Count(slot => slot.State == "clean" && !IsStandby(slot));
        var standby = Slots.Count(IsStandby);
        var leased = Slots.Count(slot => slot.State is "leased" or "reclaiming");
        var dirty = Slots.Count(slot => slot.State == "dirty_blocked");
        var hotTotal = Math.Max(ready, Slots.Count - standby);
        var standbyPart = standby > 0 ? $" · {standby} 待机" : "";
        return $"验证池 {ready}/{hotTotal} 就绪{standbyPart} · {leased} 验证 · {dirty} 待清 · 排队 {Queued} · 阻塞 {Blocked} · 完成 {Completed}";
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
            ErrorCode: RouterJson.Text(item, "errorCode"));
    }

    private static string FormatActiveLine(RouterVerifySubmissionView sub, DateTimeOffset now)
    {
        var parts = new List<string> { PhaseDisplay(sub.Phase) };
        if (sub.SlotId.Length > 0) parts.Add(ShortSlotName(sub.SlotId));
        parts.Add($"{sub.FileCount} 文件");
        var elapsed = FormatElapsed(sub.StartedAt, now);
        if (elapsed.Length > 0) parts.Add(elapsed);
        return $"• {sub.DisplayName}（{string.Join(" · ", parts)}）";
    }

    private static string FormatQueuedLine(RouterVerifySubmissionView sub) =>
        $"• {sub.DisplayName}（{PhaseDisplay(sub.Phase)} · {sub.FileCount} 文件）";

    private static string FormatRecentLine(RouterVerifySubmissionView sub)
    {
        var icon = sub.Phase == "completed" ? "✓"
            : sub.Phase == "cancelled" ? "–"
            : "✗";
        var parts = new List<string>();
        if (sub.Phase == "completed")
            parts.Add(sub.LandedChangeset is { } cs ? $"cs:{cs.ToString(CultureInfo.InvariantCulture)}" : "仅验");
        else
            parts.Add(PhaseDisplay(sub.Phase));
        if (sub.SlotId.Length > 0) parts.Add(ShortSlotName(sub.SlotId));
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
        if (totalSeconds < 60) return $"{totalSeconds}s";
        var minutes = totalSeconds / 60;
        var secs = totalSeconds % 60;
        if (minutes < 60) return $"{minutes}m {secs:00}s";
        var hours = minutes / 60;
        return $"{hours}h {minutes % 60:00}m";
    }
}
