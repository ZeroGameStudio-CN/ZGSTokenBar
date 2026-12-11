using System.ComponentModel;
using System.Drawing.Drawing2D;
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
                return (
                    sub.DisplayName,
                    $"{PhaseDisplay(sub.Phase)} · {sub.FileCount} 文件",
                    UiTokens.TextStrong,
                    PillAccent(slot));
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
            return $"Editor PID {pid}（{mode}{ram} · {slot.EditorRunsSinceRestart} 轮）";
        }
        return slot.EditorMode == "on_demand_gui" ? "Editor 按需待机（未启动）" : "Editor 未运行";
    }

    internal static (string Line1, string Line2, string Line3) SlotDrawerLines(RouterVerifySlotView slot, DateTimeOffset now)
    {
        var csText = slot.LoadedChangeset is { } cs ? "cs:" + cs.ToString(CultureInfo.InvariantCulture) : "—";
        var line1 = $"{slot.SlotId}  ·  {ModeDisplay(slot.EditorMode)}  ·  基线 {csText}  ·  {slot.PendingCount} pending";
        string line2;
        string line3;
        if (slot.ActiveSubmission is { } sub)
        {
            var parts = new List<string> { PhaseDisplay(sub.Phase), $"{sub.FileCount} 文件" };
            var elapsed = FormatElapsed(sub.StartedAt, now);
            if (elapsed.Length > 0) parts.Add("已耗时 " + elapsed);
            if (slot.LeaseOwnerLabel.Length > 0) parts.Add(slot.LeaseOwnerLabel);
            line2 = $"任务：{sub.DisplayName}（{string.Join(" · ", parts)}）";
            line3 = slot.LastError.Length > 0 ? "备注：" + slot.LastError : EditorLine(slot);
        }
        else if (slot.DirtySample.Count > 0)
        {
            var sample = string.Join("，", slot.DirtySample.Take(4).Select(PathLeaf));
            var suffix = slot.PendingCount > slot.DirtySample.Count ? $" 等 {slot.PendingCount} 项" : "";
            line2 = $"未清样例：{sample}{suffix}";
            line3 = slot.LastError.Length > 0 ? "备注：" + slot.LastError : EditorLine(slot);
        }
        else
        {
            line2 = EditorLine(slot);
            line3 = slot.LastError.Length > 0
                ? "备注：" + slot.LastError
                : (slot.ProjectPath.Length > 0 ? slot.ProjectPath : StateDisplay(slot));
        }
        return (line1, line2, line3);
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
        lines.Add(EditorLine(slot));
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

/// <summary>Live 4-row Verify/Submit Router board with in-place accordion expansion and explicit queue drilldown.</summary>
internal sealed class RouterVerifyBoard : Control
{
    private const int HeaderLogical = 24;
    private const int HeaderGapLogical = 6;
    private const int OfflineBarLogical = 32;
    private const int SlotRowLogical = 40;
    private const int SlotGapLogical = 5;
    private const int DrawerLogical = 76;
    private const int QueuedBarLogical = 26;
    private const int QueuedGapLogical = 6;

    private enum RegionKind { Summary, SlotRow, DrawerAction, QueuedBar }
    private readonly record struct HitRegion(RectangleF Bounds, RegionKind Kind, RouterVerifySlotView? Slot, string Tooltip);

    private RouterVerifyOverviewModel _model = RouterVerifyOverviewModel.Empty;
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private readonly List<HitRegion> _regions = [];
    private string? _expandedSlotId;
    private string _pointerTooltip = "";
    private int _hoveredIndex = -1;
    private int _lastDesiredLogicalHeight;

    internal event EventHandler<bool>? PointerTooltipChanged;
    internal event EventHandler? LayoutHeightChanged;
    internal event EventHandler<RouterVerifySlotView>? InspectSlotQueueRequested;

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVerifyOverviewModel Model => _model;

    internal string? ExpandedSlotId => _expandedSlotId;
    internal string PointerTooltip => _pointerTooltip;

    internal int DesiredLogicalHeight
    {
        get
        {
            if (!_model.Available || _model.Slots.Count == 0)
                return HeaderLogical + HeaderGapLogical + OfflineBarLogical;
            var rows = _model.Slots.Count;
            var height = HeaderLogical + HeaderGapLogical + rows * SlotRowLogical + Math.Max(0, rows - 1) * SlotGapLogical;
            if (!string.IsNullOrEmpty(_expandedSlotId) && _model.Slots.Any(s => string.Equals(s.SlotId, _expandedSlotId, StringComparison.Ordinal)))
                height += DrawerLogical + 2;
            if (_model.QueuedSubmissions.Count > 0)
                height += QueuedGapLogical + QueuedBarLogical;
            return height;
        }
    }

    internal RouterVerifyBoard()
    {
        AccessibleName = "验证提交池";
        Margin = Padding.Empty;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        Invalidate();
    }

    internal void Update(JsonElement? overview)
    {
        _model = RouterVerifyOverviewModel.Parse(overview);
        if (!string.IsNullOrEmpty(_expandedSlotId)
            && (!_model.Available || _model.Slots.All(s => !string.Equals(s.SlotId, _expandedSlotId, StringComparison.Ordinal))))
        {
            _expandedSlotId = null;
        }
        AccessibleDescription = _model.Available ? _model.AccessibleSummary() : "Verify/Submit Router 未连接";
        var nextHeight = DesiredLogicalHeight;
        var heightChanged = nextHeight != _lastDesiredLogicalHeight;
        _lastDesiredLogicalHeight = nextHeight;
        if (heightChanged) LayoutHeightChanged?.Invoke(this, EventArgs.Empty);
        RefreshHoverTooltip();
        Invalidate();
    }

    internal void ToggleSlot(string slotId)
    {
        if (!_model.Available || _model.Slots.All(s => !string.Equals(s.SlotId, slotId, StringComparison.Ordinal)))
            return;
        _expandedSlotId = string.Equals(_expandedSlotId, slotId, StringComparison.Ordinal) ? null : slotId;
        var nextHeight = DesiredLogicalHeight;
        if (nextHeight != _lastDesiredLogicalHeight)
        {
            _lastDesiredLogicalHeight = nextHeight;
            LayoutHeightChanged?.Invoke(this, EventArgs.Empty);
        }
        Invalidate();
    }

    internal RectangleF GetSlotRowBounds(string slotId) =>
        _regions.FirstOrDefault(r => r.Kind == RegionKind.SlotRow && string.Equals(r.Slot?.SlotId, slotId, StringComparison.Ordinal)).Bounds;

    internal RectangleF GetExpandedActionBounds() =>
        _regions.FirstOrDefault(r => r.Kind == RegionKind.DrawerAction).Bounds;

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var hit = FindRegion(e.Location);
        var changed = hit != _hoveredIndex;
        _hoveredIndex = hit;
        var clickable = hit >= 0 && _regions[hit].Kind is RegionKind.SlotRow or RegionKind.DrawerAction;
        var nextCursor = clickable ? Cursors.Hand : Cursors.Default;
        if (Cursor != nextCursor) Cursor = nextCursor;
        if (changed) Invalidate();
        var nextTip = hit >= 0 ? _regions[hit].Tooltip : (_model.Available ? _model.SummaryTooltip() : "");
        UpdatePointerTooltip(nextTip, changed);
    }

    protected override void OnMouseClick(MouseEventArgs e)
    {
        base.OnMouseClick(e);
        if (e.Button != MouseButtons.Left) return;
        var hit = FindRegion(e.Location);
        if (hit < 0) return;
        var region = _regions[hit];
        if (region.Kind == RegionKind.SlotRow && region.Slot is { } rowSlot)
        {
            ToggleSlot(rowSlot.SlotId);
        }
        else if (region.Kind == RegionKind.DrawerAction && region.Slot is { } actionSlot)
        {
            InspectSlotQueueRequested?.Invoke(this, actionSlot);
        }
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (Cursor != Cursors.Default) Cursor = Cursors.Default;
        if (_hoveredIndex != -1)
        {
            _hoveredIndex = -1;
            Invalidate();
            UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: true);
        }
    }

    private int FindRegion(Point location)
    {
        for (var i = _regions.Count - 1; i >= 0; i--)
        {
            if (_regions[i].Bounds.Contains(location))
                return i;
        }
        return -1;
    }

    private void RefreshHoverTooltip()
    {
        if (!IsHandleCreated || !ClientRectangle.Contains(PointToClient(Cursor.Position)))
        {
            _hoveredIndex = -1;
            UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: false);
            return;
        }
        var hit = FindRegion(PointToClient(Cursor.Position));
        _hoveredIndex = hit;
        var next = hit >= 0 ? _regions[hit].Tooltip : (_model.Available ? _model.SummaryTooltip() : "");
        UpdatePointerTooltip(next, regionChanged: false);
    }

    private void UpdatePointerTooltip(string next, bool regionChanged)
    {
        if (!regionChanged && string.Equals(_pointerTooltip, next, StringComparison.Ordinal)) return;
        _pointerTooltip = next;
        PointerTooltipChanged?.Invoke(this, regionChanged);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        var s = RouterVisualGeometry.Scale(this);
        var surface = Parent?.BackColor ?? _palette.Surface;
        g.Clear(surface);
        _regions.Clear();
        if (Width <= 8 || Height <= 8) return;

        UiPaint.PrepareQuality(g);
        var now = DateTimeOffset.UtcNow;
        var headerH = HeaderLogical * s;
        using var titleFont = new Font("Segoe UI", UiTokens.FontBody * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var kpiLabelFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var kpiValueFont = new Font("Segoe UI", 10.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var pillFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var primaryFont = new Font("Microsoft YaHei UI", 11f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var secondaryFont = new Font("Microsoft YaHei UI", 10.2f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var metricFont = new Font("Segoe UI", 10.5f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var drawerFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var linkFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Bold, GraphicsUnit.Pixel);

        const string heading = "验证提交池";
        var headingW = MonitorStripPaint.MeasureWidth(g, heading, titleFont);
        TextRenderer.DrawText(g, heading, titleFont,
            new Rectangle(0, 0, headingW + (int)(6 * s), (int)Math.Round(headerH)),
            UiTokens.TextStrong, MonitorStripPaint.DrawFlags);

        if (!_model.Available || _model.Slots.Count == 0)
        {
            TextRenderer.DrawText(g, "未连接", secondaryFont,
                new Rectangle(headingW + (int)(10 * s), 0, Width - headingW - (int)(12 * s), (int)Math.Round(headerH)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags);
            var offlineRect = new RectangleF(0.5f, headerH + HeaderGapLogical * s, Math.Max(1f, Width - 1f), OfflineBarLogical * s);
            var offlineFill = UiTokens.Mix(surface, Color.White, .024f);
            UiPaint.CardShell(g, offlineRect, offlineFill, UiTokens.Border(surface), UiTokens.RadiusControl * s);
            TextRenderer.DrawText(g, "Verify/Submit Router 未连接或当前监视服务未启用验证池", secondaryFont,
                Rectangle.Round(RectangleF.Inflate(offlineRect, -10 * s, 0)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            base.OnPaint(e);
            return;
        }

        var ready = _model.Slots.Count(slot => slot.State == "clean" && !RouterVerifyOverviewModel.IsStandby(slot));
        var standby = _model.Slots.Count(RouterVerifyOverviewModel.IsStandby);
        var dirty = _model.Slots.Count(slot => slot.State == "dirty_blocked");
        var hotTotal = Math.Max(ready, _model.Slots.Count - standby);
        var kpis = new List<MonitorKpiItem>(4)
        {
            new("热备", $"{ready}/{hotTotal}", ready > 0 ? UiTokens.Positive : UiTokens.Muted),
        };
        if (_model.Active > 0)
            kpis.Add(new("执行", _model.Active.ToString(CultureInfo.InvariantCulture), UiTokens.Info));
        kpis.Add(new("排队", _model.Queued.ToString(CultureInfo.InvariantCulture), _model.Queued > 0 ? UiTokens.Accent : UiTokens.Muted));
        if (_model.Blocked > 0)
            kpis.Add(new("阻塞", _model.Blocked.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        else if (dirty > 0)
            kpis.Add(new("待清", dirty.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        else
            kpis.Add(new("完成", _model.Completed.ToString(CultureInfo.InvariantCulture), _model.Completed > 0 ? UiTokens.Positive : UiTokens.Muted));

        var kpiEstimate = 0f;
        for (var i = 0; i < kpis.Count; i++)
        {
            if (i > 0) kpiEstimate += 20f * s;
            kpiEstimate += MonitorStripPaint.MeasureWidth(g, kpis[i].Label, kpiLabelFont)
                + 4f * s
                + MonitorStripPaint.MeasureWidth(g, kpis[i].Value, kpiValueFont);
        }
        var kpiStart = Math.Max(headingW + 14f * s, Width - kpiEstimate - 2f * s);
        MonitorStripPaint.DrawKpiItems(g, kpiStart, Width, 0, headerH, kpis, kpiLabelFont, kpiValueFont, kpiLabelFont, s);
        _regions.Add(new(new RectangleF(kpiStart, 0, Width - kpiStart, headerH), RegionKind.Summary, null, _model.SummaryTooltip(now)));

        var y = headerH + HeaderGapLogical * s;
        var rowH = SlotRowLogical * s;
        var gap = SlotGapLogical * s;
        var rowFillBase = UiTokens.Mix(surface, Color.White, .03f);
        var rowBorderBase = UiTokens.Border(surface);
        var pillW = 74f * s;
        var pillH = 22f * s;
        var rightMetricW = 74f * s;
        var chevronAreaW = 20f * s;
        var pointer = IsHandleCreated ? PointToClient(Cursor.Position) : new Point(-10000, -10000);
        var pointerInside = ClientRectangle.Contains(pointer);

        for (var i = 0; i < _model.Slots.Count; i++)
        {
            var slot = _model.Slots[i];
            var expanded = string.Equals(_expandedSlotId, slot.SlotId, StringComparison.Ordinal);
            var rowRect = new RectangleF(0.5f, y, Math.Max(1f, Width - 1f), rowH);
            var accent = RouterVerifyOverviewModel.PillAccent(slot);
            var hovered = pointerInside && rowRect.Contains(pointer);
            var rowFill = expanded
                ? UiTokens.Mix(rowFillBase, accent, .08f)
                : hovered
                    ? UiTokens.Mix(rowFillBase, accent, .06f)
                    : rowFillBase;
            var rowBorder = expanded
                ? accent.WithAlpha(155)
                : hovered
                    ? accent.WithAlpha(105)
                    : rowBorderBase;
            UiPaint.CardShell(g, rowRect, rowFill, rowBorder, UiTokens.RadiusControl * s);

            // Subtle left semantic accent bar for active / blocked slots.
            if (slot.State is "leased" or "reclaiming" or "dirty_blocked" || expanded)
            {
                var stripe = new RectangleF(rowRect.X + 1.5f * s, rowRect.Y + 8f * s, 2.5f * s, rowRect.Height - 16f * s);
                using var stripeBrush = new SolidBrush(accent.WithAlpha(expanded ? 235 : 190));
                UiPaint.FillRounded(g, stripeBrush, stripe, 1.5f * s);
            }

            var padX = 10f * s;
            var pillRect = new RectangleF(rowRect.X + padX, rowRect.Y + (rowH - pillH) / 2f, pillW, pillH);
            UiPaint.Pill(g, pillRect, RouterVerifyOverviewModel.PillLabel(slot), pillFont, accent, rowFill, s, dot: true);

            var rightX = rowRect.Right - padX - chevronAreaW - rightMetricW;
            var textLeft = pillRect.Right + 10f * s;
            var textAvailW = Math.Max(20f, rightX - textLeft - 8f * s);
            var (primary, secondary, primaryColor, secondaryColor) = RouterVerifyOverviewModel.SlotInlineSummary(slot);
            var primaryW = MonitorStripPaint.MeasureWidth(g, primary, primaryFont);
            var rowIntY = (int)Math.Round(rowRect.Y);
            var rowIntH = (int)Math.Round(rowRect.Height);

            if (secondary.Length == 0 || primaryW + 24f * s >= textAvailW)
            {
                var combined = secondary.Length > 0 ? $"{primary}  ·  {secondary}" : primary;
                TextRenderer.DrawText(g, combined, primaryFont,
                    new Rectangle((int)Math.Round(textLeft), rowIntY, (int)Math.Floor(textAvailW), rowIntH),
                    primaryColor, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            }
            else
            {
                var pDrawW = Math.Min(primaryW, (int)Math.Floor(textAvailW));
                TextRenderer.DrawText(g, primary, primaryFont,
                    new Rectangle((int)Math.Round(textLeft), rowIntY, pDrawW, rowIntH),
                    primaryColor, MonitorStripPaint.DrawFlags);
                var sepX = textLeft + pDrawW + 8f * s;
                var secAvail = (int)Math.Floor(textLeft + textAvailW - sepX);
                if (secAvail > 12)
                {
                    TextRenderer.DrawText(g, "·  " + secondary, secondaryFont,
                        new Rectangle((int)Math.Round(sepX), rowIntY, secAvail, rowIntH),
                        secondaryColor, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                }
            }

            var (metricText, metricColor) = RouterVerifyOverviewModel.SlotRightMetric(slot, now);
            TextRenderer.DrawText(g, metricText, metricFont,
                new Rectangle((int)Math.Round(rightX), rowIntY, (int)Math.Round(rightMetricW), rowIntH),
                metricColor, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.VerticalCenter | TextFormatFlags.Right);

            DrawChevron(g, rowRect.Right - padX - chevronAreaW / 2f + 2f * s, rowRect.Y + rowH / 2f, expanded, hovered ? UiTokens.TextStrong : UiTokens.Muted, s);
            _regions.Add(new(rowRect, RegionKind.SlotRow, slot, RouterVerifyOverviewModel.SlotTooltip(slot, now)));
            y += rowH;

            if (expanded)
            {
                y += 2f * s;
                var drawerH = DrawerLogical * s;
                var drawerRect = new RectangleF(6f * s, y, Math.Max(1f, Width - 12f * s), drawerH);
                var drawerFill = UiTokens.Mix(surface, _palette.Background, .38f);
                UiPaint.CardShell(g, drawerRect, drawerFill, accent.WithAlpha(95), UiTokens.RadiusControl * s);

                var (line1, line2, line3) = RouterVerifyOverviewModel.SlotDrawerLines(slot, now);
                var innerX = drawerRect.X + 10f * s;
                var innerW = Math.Max(20f, drawerRect.Width - 20f * s);
                var lineH = 20f * s;
                var dY = drawerRect.Y + 6f * s;
                TextRenderer.DrawText(g, line1, drawerFont,
                    new Rectangle((int)Math.Round(innerX), (int)Math.Round(dY), (int)Math.Floor(innerW), (int)Math.Round(lineH)),
                    UiTokens.TextSecondary, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                dY += lineH + 1f * s;
                TextRenderer.DrawText(g, line2, drawerFont,
                    new Rectangle((int)Math.Round(innerX), (int)Math.Round(dY), (int)Math.Floor(innerW), (int)Math.Round(lineH)),
                    slot.State == "dirty_blocked" ? UiTokens.Warning : UiTokens.Text, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                dY += lineH + 2f * s;

                var actionText = $"查看 {slot.ShortLabel} 队列与历史 →";
                var actionW = MonitorStripPaint.MeasureWidth(g, actionText, linkFont) + 16f * s;
                var actionH = 22f * s;
                var actionRect = new RectangleF(drawerRect.Right - 10f * s - actionW, dY - 1f * s, actionW, actionH);
                var actionHovered = pointerInside && actionRect.Contains(pointer);
                var actionBg = UiTokens.Mix(drawerFill, UiTokens.Accent, actionHovered ? .22f : .12f);
                UiPaint.CardShell(g, actionRect, actionBg, UiTokens.Accent.WithAlpha(actionHovered ? 200 : 120), 5f * s);
                TextRenderer.DrawText(g, actionText, linkFont, Rectangle.Round(actionRect),
                    UiTokens.Accent, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
                _regions.Add(new(actionRect, RegionKind.DrawerAction, slot, $"切换到「队列与历史」并筛选 {slot.SlotId}"));

                var line3Avail = Math.Max(0, (int)Math.Floor(actionRect.X - innerX - 10f * s));
                if (line3Avail > 24)
                {
                    TextRenderer.DrawText(g, line3, drawerFont,
                        new Rectangle((int)Math.Round(innerX), (int)Math.Round(dY), line3Avail, (int)Math.Round(lineH)),
                        UiTokens.Muted, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                }

                y += drawerH;
            }

            if (i + 1 < _model.Slots.Count) y += gap;
        }

        if (_model.QueuedSubmissions.Count > 0)
        {
            y += QueuedGapLogical * s;
            var qRect = new RectangleF(0.5f, y, Math.Max(1f, Width - 1f), QueuedBarLogical * s);
            var qFill = UiTokens.Mix(surface, UiTokens.Accent, .06f);
            UiPaint.CardShell(g, qRect, qFill, UiTokens.Accent.WithAlpha(85), UiTokens.RadiusControl * s);
            var qNames = string.Join("  ·  ", _model.QueuedSubmissions.Take(3).Select(sub => $"{sub.DisplayName}（{sub.FileCount} 文件）"));
            var more = _model.Queued > 3 ? $"  等 {_model.Queued} 项" : "";
            var qText = $"验证队列 ({_model.Queued})：{qNames}{more}";
            TextRenderer.DrawText(g, qText, secondaryFont,
                Rectangle.Round(RectangleF.Inflate(qRect, -10 * s, 0)),
                UiTokens.TextSecondary, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            _regions.Add(new(qRect, RegionKind.QueuedBar, null, _model.SummaryTooltip(now)));
        }
        base.OnPaint(e);
    }

    private static void DrawChevron(Graphics g, float cx, float cy, bool expanded, Color color, float s)
    {
        var prev = g.SmoothingMode;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        using var pen = new Pen(color, Math.Max(1.3f, 1.35f * s))
        {
            StartCap = LineCap.Round,
            EndCap = LineCap.Round,
            LineJoin = LineJoin.Round,
        };
        if (expanded)
            g.DrawLines(pen, [new PointF(cx - 3.5f * s, cy - 1.5f * s), new PointF(cx, cy + 2f * s), new PointF(cx + 3.5f * s, cy - 1.5f * s)]);
        else
            g.DrawLines(pen, [new PointF(cx - 1.5f * s, cy - 3.5f * s), new PointF(cx + 2f * s, cy), new PointF(cx - 1.5f * s, cy + 3.5f * s)]);
        g.SmoothingMode = prev;
    }
}

/// <summary>Compact recent completions feed for the Router overview tab with an explicit jump-to-history link.</summary>
internal sealed class RouterRecentFeed : Control
{
    private const int HeaderLogical = 24;
    private const int HeaderGapLogical = 6;

    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private IReadOnlyList<RouterRecentItem> _items = [];
    private string _sourceBadge = "验证提交池";
    private RectangleF _viewAllBounds;
    private readonly List<(RectangleF Bounds, string Tooltip)> _rowRegions = [];
    private bool _viewAllHovered;
    private int _hoveredRow = -1;
    private string _pointerTooltip = "";

    internal event EventHandler? ViewAllHistoryRequested;
    internal event EventHandler<bool>? PointerTooltipChanged;

    internal IReadOnlyList<RouterRecentItem> Items => _items;
    internal RectangleF ViewAllLinkBounds => _viewAllBounds;
    internal string PointerTooltip => _pointerTooltip;

    internal RouterRecentFeed()
    {
        AccessibleName = "近期动态";
        Margin = Padding.Empty;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        Invalidate();
    }

    internal void Update(IReadOnlyList<RouterRecentItem> items, string sourceBadge)
    {
        _items = items;
        _sourceBadge = sourceBadge;
        AccessibleDescription = items.Count == 0
            ? "暂无近期动态"
            : $"近期动态 {items.Count} 条：{string.Join("；", items.Take(3).Select(i => i.Title))}";
        Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var overLink = !_viewAllBounds.IsEmpty && _viewAllBounds.Contains(e.Location);
        var rowHit = -1;
        if (!overLink)
        {
            for (var i = 0; i < _rowRegions.Count; i++)
            {
                if (_rowRegions[i].Bounds.Contains(e.Location))
                {
                    rowHit = i;
                    break;
                }
            }
        }
        var changed = overLink != _viewAllHovered || rowHit != _hoveredRow;
        _viewAllHovered = overLink;
        _hoveredRow = rowHit;
        var nextCursor = overLink ? Cursors.Hand : Cursors.Default;
        if (Cursor != nextCursor) Cursor = nextCursor;
        if (changed) Invalidate();
        var nextTip = overLink
            ? "切换到「队列与历史」查看完整筛选、统计与导出"
            : rowHit >= 0 ? _rowRegions[rowHit].Tooltip : "";
        UpdatePointerTooltip(nextTip, changed);
    }

    protected override void OnMouseClick(MouseEventArgs e)
    {
        base.OnMouseClick(e);
        if (e.Button == MouseButtons.Left && !_viewAllBounds.IsEmpty && _viewAllBounds.Contains(e.Location))
            ViewAllHistoryRequested?.Invoke(this, EventArgs.Empty);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (Cursor != Cursors.Default) Cursor = Cursors.Default;
        if (_viewAllHovered || _hoveredRow != -1)
        {
            _viewAllHovered = false;
            _hoveredRow = -1;
            Invalidate();
            UpdatePointerTooltip("", regionChanged: true);
        }
    }

    private void UpdatePointerTooltip(string next, bool regionChanged)
    {
        if (!regionChanged && string.Equals(_pointerTooltip, next, StringComparison.Ordinal)) return;
        _pointerTooltip = next;
        PointerTooltipChanged?.Invoke(this, regionChanged);
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        var s = RouterVisualGeometry.Scale(this);
        var surface = Parent?.BackColor ?? _palette.Surface;
        g.Clear(surface);
        _rowRegions.Clear();
        _viewAllBounds = RectangleF.Empty;
        if (Width <= 8 || Height <= 8) return;

        UiPaint.PrepareQuality(g);
        var headerH = HeaderLogical * s;
        using var titleFont = new Font("Segoe UI", UiTokens.FontBody * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var badgeFont = new Font("Microsoft YaHei UI", 9.6f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var linkFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var rowTitleFont = new Font("Microsoft YaHei UI", 10.6f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var tagFont = new Font("Microsoft YaHei UI", 9.6f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var metaFont = new Font("Segoe UI", 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);

        const string heading = "近期动态";
        var headingW = MonitorStripPaint.MeasureWidth(g, heading, titleFont);
        TextRenderer.DrawText(g, heading, titleFont,
            new Rectangle(0, 0, headingW + (int)(6 * s), (int)Math.Round(headerH)),
            UiTokens.TextStrong, MonitorStripPaint.DrawFlags);

        if (_sourceBadge.Length > 0)
        {
            TextRenderer.DrawText(g, "·  " + _sourceBadge, badgeFont,
                new Rectangle(headingW + (int)(8 * s), 0, (int)(160 * s), (int)Math.Round(headerH)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags);
        }

        const string linkText = "查看全部历史 →";
        var linkW = MonitorStripPaint.MeasureWidth(g, linkText, linkFont) + 12f * s;
        var linkH = 22f * s;
        _viewAllBounds = new RectangleF(Math.Max(headingW + 16f * s, Width - linkW), (headerH - linkH) / 2f, linkW, linkH);
        if (_viewAllHovered)
        {
            UiPaint.CardShell(g, _viewAllBounds, UiTokens.Mix(surface, UiTokens.Accent, .14f), UiTokens.Accent.WithAlpha(110), 5f * s);
        }
        TextRenderer.DrawText(g, linkText, linkFont, Rectangle.Round(_viewAllBounds),
            UiTokens.Accent, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);

        var bodyTop = headerH + HeaderGapLogical * s;
        var bodyH = Math.Max(0f, Height - bodyTop);
        if (_items.Count == 0 || bodyH < 24f * s)
        {
            if (bodyH >= 24f * s)
            {
                TextRenderer.DrawText(g, "暂无近期完成记录", rowTitleFont,
                    new Rectangle(0, (int)Math.Round(bodyTop), Width, (int)Math.Round(bodyH)),
                    UiTokens.Muted, TextFormatFlags.SingleLine | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
            }
            base.OnPaint(e);
            return;
        }

        var maxTarget = Math.Min(5, _items.Count);
        var desiredRowH = Math.Clamp(bodyH / Math.Max(1, maxTarget), 26f * s, 34f * s);
        var visibleCount = Math.Min(maxTarget, Math.Max(1, (int)Math.Floor(bodyH / desiredRowH)));
        var rowH = Math.Min(34f * s, bodyH / visibleCount);

        using var dividerPen = new Pen(UiTokens.Mix(surface, Color.White, .06f), 1f);
        var durationW = 54f * s;
        var slotW = 34f * s;
        var iconW = 20f * s;

        for (var i = 0; i < visibleCount; i++)
        {
            var item = _items[i];
            var y = bodyTop + i * rowH;
            var rowRect = new RectangleF(0, y, Width, rowH);
            if (i == _hoveredRow)
            {
                using var hoverBrush = new SolidBrush(UiTokens.Mix(surface, Color.White, .04f));
                UiPaint.FillRounded(g, hoverBrush, RectangleF.Inflate(rowRect, 0, -1f * s), 4f * s);
            }
            if (i > 0)
            {
                g.DrawLine(dividerPen, 4f * s, y, Width - 4f * s, y);
            }

            var intY = (int)Math.Round(y);
            var intH = (int)Math.Round(rowH);
            DrawOutcomeGlyph(g, 4f * s + iconW / 2f, y + rowH / 2f, item.Icon, item.Accent, s);

            var durX = Width - 6f * s - durationW;
            TextRenderer.DrawText(g, item.DurationText, metaFont,
                new Rectangle((int)Math.Round(durX), intY, (int)Math.Round(durationW), intH),
                UiTokens.TextSecondary, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.Right | TextFormatFlags.VerticalCenter);

            var rightCursor = durX - 6f * s;
            if (item.SourceTag.Length > 0)
            {
                var sW = Math.Max(slotW, MonitorStripPaint.MeasureWidth(g, item.SourceTag, metaFont) + 4f * s);
                rightCursor -= sW;
                TextRenderer.DrawText(g, item.SourceTag, metaFont,
                    new Rectangle((int)Math.Round(rightCursor), intY, (int)Math.Round(sW), intH),
                    UiTokens.Muted, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
                rightCursor -= 6f * s;
            }

            if (item.TagText.Length > 0)
            {
                var tagW = Math.Max(46f * s, MonitorStripPaint.MeasureWidth(g, item.TagText, tagFont) + 14f * s);
                var tagH = Math.Min(rowH - 8f * s, 20f * s);
                rightCursor -= tagW;
                var tagRect = new RectangleF(rightCursor, y + (rowH - tagH) / 2f, tagW, tagH);
                UiPaint.Pill(g, tagRect, item.TagText, tagFont, item.TagColor, surface, s, dot: false);
                rightCursor -= 8f * s;
            }

            var titleX = 4f * s + iconW + 4f * s;
            var titleAvail = Math.Max(20, (int)Math.Floor(rightCursor - titleX));
            TextRenderer.DrawText(g, item.Title, rowTitleFont,
                new Rectangle((int)Math.Round(titleX), intY, titleAvail, intH),
                UiTokens.Text, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);

            _rowRegions.Add((rowRect, item.Tooltip));
        }
        base.OnPaint(e);
    }

    private static void DrawOutcomeGlyph(Graphics g, float cx, float cy, string icon, Color color, float s)
    {
        var prev = g.SmoothingMode;
        g.SmoothingMode = SmoothingMode.AntiAlias;
        using var pen = new Pen(color, Math.Max(1.4f, 1.55f * s))
        {
            StartCap = LineCap.Round,
            EndCap = LineCap.Round,
            LineJoin = LineJoin.Round,
        };
        if (icon == "✓")
        {
            g.DrawLines(pen, [new PointF(cx - 3.6f * s, cy + 0.2f * s), new PointF(cx - 1.0f * s, cy + 2.8f * s), new PointF(cx + 3.8f * s, cy - 2.8f * s)]);
        }
        else if (icon == "✗")
        {
            g.DrawLine(pen, cx - 3.0f * s, cy - 3.0f * s, cx + 3.0f * s, cy + 3.0f * s);
            g.DrawLine(pen, cx - 3.0f * s, cy + 3.0f * s, cx + 3.0f * s, cy - 3.0f * s);
        }
        else
        {
            g.DrawLine(pen, cx - 3.2f * s, cy, cx + 3.2f * s, cy);
        }
        g.SmoothingMode = prev;
    }
}
