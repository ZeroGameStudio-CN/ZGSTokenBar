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
            .Take(5)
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

    private static string ModeDisplay(string editorMode) => editorMode switch
    {
        "batchmode" or "warm_batchmode" => "后台常驻",
        "on_demand_gui" => "按需界面",
        "gui" => "界面模式",
        _ => editorMode,
    };

    private static string StateDisplay(RouterVerifySlotView slot) => slot.State switch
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
        if (slot.EditorPid is { } pid)
        {
            var ram = slot.EditorRamMb is { } mb ? $" · {mb / 1024d:0.0} GB" : "";
            var mode = slot.EditorModeActive.Length > 0 ? slot.EditorModeActive : "running";
            lines.Add($"Editor PID {pid}（{mode}{ram} · {slot.EditorRunsSinceRestart} 轮）");
        }
        else
        {
            lines.Add(slot.EditorMode == "on_demand_gui" ? "Editor 按需待机（未启动）" : "Editor 未运行");
        }
        if (slot.DirtySample.Count > 0)
            lines.Add("未清变更样例：" + string.Join("，", slot.DirtySample.Select(path =>
            {
                var trimmed = path.TrimEnd('/', '\\');
                var leaf = Path.GetFileName(trimmed);
                return string.IsNullOrEmpty(leaf) ? path : leaf;
            })));
        if (slot.LastError.Length > 0)
            lines.Add("备注：" + slot.LastError);
        lines.Add("点击切换该槽位队列；再次点击回到全部项目");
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

    private static string FormatDuration(int totalSeconds)
    {
        if (totalSeconds < 60) return $"{totalSeconds}s";
        var minutes = totalSeconds / 60;
        var secs = totalSeconds % 60;
        if (minutes < 60) return $"{minutes}m {secs:00}s";
        var hours = minutes / 60;
        return $"{hours}h {minutes % 60:00}m";
    }
}

/// <summary>Compact owner-drawn strip showing managed Verify/Submit Router slots and queue KPIs.</summary>
internal sealed class RouterVerifyStrip : Control
{
    private RouterVerifyOverviewModel _model = RouterVerifyOverviewModel.Empty;
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private readonly List<(RectangleF Bounds, RouterVerifySlotView? Slot, string Tooltip)> _regions = [];
    private string _pointerTooltip = "";
    private string _selectedProjectPath = "";
    private int _hoveredRegion = -1;

    internal event EventHandler<bool>? PointerTooltipChanged;
    internal event EventHandler<RouterVerifySlotView>? SlotClicked;

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVerifyOverviewModel Model => _model;

    internal int DesiredLogicalHeight => _model.Available ? 32 : 0;
    internal string PointerTooltip => _pointerTooltip;

    internal RouterVerifyStrip()
    {
        AccessibleName = "验证槽位池";
        Margin = Padding.Empty;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        Invalidate();
    }

    internal void SetSelectedProjectPath(string? projectPath)
    {
        var normalized = NormalizePath(projectPath);
        if (string.Equals(_selectedProjectPath, normalized, StringComparison.OrdinalIgnoreCase)) return;
        _selectedProjectPath = normalized;
        Invalidate();
    }

    internal void Update(JsonElement? overview)
    {
        var previousSlotId = _hoveredRegion >= 0 && _hoveredRegion < _regions.Count
            ? _regions[_hoveredRegion].Slot?.SlotId
            : null;
        _model = RouterVerifyOverviewModel.Parse(overview);
        AccessibleDescription = _model.AccessibleSummary();
        if (_model.Available && previousSlotId is not null
            && IsHandleCreated && ClientRectangle.Contains(PointToClient(Cursor.Position)))
        {
            var matched = _model.Slots.FirstOrDefault(slot => string.Equals(slot.SlotId, previousSlotId, StringComparison.Ordinal));
            if (matched is not null)
            {
                var updatedTooltip = RouterVerifyOverviewModel.SlotTooltip(matched);
                _regions[_hoveredRegion] = _regions[_hoveredRegion] with { Slot = matched, Tooltip = updatedTooltip };
                UpdatePointerTooltip(updatedTooltip, regionChanged: false);
                Invalidate();
                return;
            }
        }
        _hoveredRegion = -1;
        if (Cursor != Cursors.Default) Cursor = Cursors.Default;
        UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: false);
        Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var hit = HitRegion(e.Location);
        var next = hit >= 0 ? _regions[hit].Tooltip : (_model.Available ? _model.SummaryTooltip() : "");
        var changed = hit != _hoveredRegion;
        _hoveredRegion = hit;
        var nextCursor = hit >= 0 && _regions[hit].Slot is not null ? Cursors.Hand : Cursors.Default;
        if (Cursor != nextCursor) Cursor = nextCursor;
        if (changed) Invalidate();
        UpdatePointerTooltip(next, changed);
    }

    protected override void OnMouseClick(MouseEventArgs e)
    {
        base.OnMouseClick(e);
        if (e.Button != MouseButtons.Left) return;
        var hit = HitRegion(e.Location);
        if (hit >= 0 && _regions[hit].Slot is { } slot)
            SlotClicked?.Invoke(this, slot);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (Cursor != Cursors.Default) Cursor = Cursors.Default;
        if (_hoveredRegion != -1)
        {
            _hoveredRegion = -1;
            Invalidate();
            UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: true);
        }
    }

    private int HitRegion(Point location)
    {
        for (var i = 0; i < _regions.Count; i++)
        {
            if (_regions[i].Bounds.Contains(location))
                return i;
        }
        return -1;
    }

    private static string NormalizePath(string? path) =>
        string.IsNullOrWhiteSpace(path)
            ? ""
            : path.Trim().Replace('/', '\\').TrimEnd('\\');

    private bool IsSlotSelected(RouterVerifySlotView slot)
    {
        if (_selectedProjectPath.Length == 0) return false;
        var slotPath = NormalizePath(slot.ProjectPath);
        if (slotPath.Length > 0 && string.Equals(slotPath, _selectedProjectPath, StringComparison.OrdinalIgnoreCase))
            return true;
        return string.Equals(Path.GetFileName(_selectedProjectPath), slot.SlotId, StringComparison.OrdinalIgnoreCase);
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
        var previousHoveredSlotId = _hoveredRegion >= 0 && _hoveredRegion < _regions.Count
            ? _regions[_hoveredRegion].Slot?.SlotId
            : null;
        _regions.Clear();
        if (!_model.Available || Width <= 4 || Height <= 4)
        {
            g.Clear(Parent?.BackColor ?? _palette.Surface);
            return;
        }

        var bounds = MonitorStripPaint.DrawInsetCard(g, this, _palette, s);
        var padX = 8f * s;
        var left = bounds.X + padX;
        var right = bounds.Right - padX;
        var fill = UiTokens.Mix(Parent?.BackColor ?? _palette.Surface, Color.White, .032f);

        using var headingFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var pillFont = new Font("Microsoft YaHei UI", 9.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var labelFont = new Font("Microsoft YaHei UI", 9.8f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var valueFont = new Font("Segoe UI", 10.5f * s, FontStyle.Bold, GraphicsUnit.Pixel);

        const string heading = "验证池";
        var headingW = MonitorStripPaint.MeasureWidth(g, heading, headingFont);
        var headingRect = new Rectangle((int)Math.Round(left), 0, headingW, Height);
        TextRenderer.DrawText(g, heading, headingFont, headingRect, UiTokens.TextSecondary, MonitorStripPaint.DrawFlags);

        var kpis = new List<MonitorKpiItem>(2)
        {
            new("排队", _model.Queued.ToString(CultureInfo.InvariantCulture), _model.Queued > 0 ? UiTokens.Accent : UiTokens.Muted),
            _model.Blocked > 0
                ? new("阻塞", _model.Blocked.ToString(CultureInfo.InvariantCulture), UiTokens.Negative)
                : _model.Active > 0
                    ? new("进行", _model.Active.ToString(CultureInfo.InvariantCulture), UiTokens.Info)
                    : new("完成", _model.Completed.ToString(CultureInfo.InvariantCulture), _model.Completed > 0 ? UiTokens.Positive : UiTokens.Muted),
        };
        var kpiEstimate = 0f;
        for (var i = 0; i < kpis.Count; i++)
        {
            if (i > 0) kpiEstimate += 18f * s;
            kpiEstimate += MonitorStripPaint.MeasureWidth(g, kpis[i].Label, labelFont)
                + 4f * s
                + MonitorStripPaint.MeasureWidth(g, kpis[i].Value, valueFont);
        }
        var kpiStart = Math.Max(left + headingW + 12f * s, right - kpiEstimate - 4f * s);

        var cursor = left + headingW + 8f * s;
        var pillH = Math.Min(Height - 8f * s, 21f * s);
        var pillY = (Height - pillH) / 2f;
        var slotMaxX = kpiStart - 8f * s;
        var now = DateTimeOffset.UtcNow;
        var nextHoveredIndex = -1;
        for (var i = 0; i < _model.Slots.Count; i++)
        {
            var slot = _model.Slots[i];
            var text = RouterVerifyOverviewModel.PillLabel(slot);
            var pillW = Math.Max(48f * s, MonitorStripPaint.MeasureWidth(g, text, pillFont) + 20f * s);
            if (cursor + pillW > slotMaxX) break;
            var rect = new RectangleF(cursor, pillY, pillW, pillH);
            var accent = RouterVerifyOverviewModel.PillAccent(slot);
            var isSelected = IsSlotSelected(slot);
            var isHovered = string.Equals(previousHoveredSlotId, slot.SlotId, StringComparison.Ordinal);
            var pillBg = isHovered || isSelected ? UiTokens.Mix(fill, accent, isSelected ? .12f : .07f) : fill;
            UiPaint.Pill(g, rect, text, pillFont, accent, pillBg, s, dot: true);
            if (isSelected || isHovered)
            {
                var prevSmoothing = g.SmoothingMode;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                var borderRect = new RectangleF(rect.X + 0.5f, rect.Y + 0.5f, Math.Max(1f, rect.Width - 1f), Math.Max(1f, rect.Height - 1f));
                using var path = UiPaint.RoundedPath(borderRect, UiTokens.RadiusPill * s);
                using var pen = new Pen(accent.WithAlpha(isSelected ? 190 : 120), Math.Max(1f, s));
                g.DrawPath(pen, path);
                g.SmoothingMode = prevSmoothing;
            }
            if (isHovered) nextHoveredIndex = _regions.Count;
            _regions.Add((rect, slot, RouterVerifyOverviewModel.SlotTooltip(slot, now)));
            cursor += pillW + 5f * s;
        }
        _hoveredRegion = nextHoveredIndex;

        if (right > kpiStart + 12f * s)
        {
            MonitorStripPaint.DrawKpiItems(g, kpiStart, right, 2f * s, Height - 4f * s, kpis, labelFont, valueFont, labelFont, s);
            _regions.Add((new RectangleF(kpiStart, 0, right - kpiStart, Height), null, _model.SummaryTooltip(now)));
        }
    }
}
