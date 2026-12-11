using System.ComponentModel;
using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

internal sealed record RouterVerifySlotView(
    string SlotId,
    string ShortLabel,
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
    IReadOnlyList<string> DirtySample);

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
    IReadOnlyList<string> ActiveLines,
    IReadOnlyList<string> QueuedLines)
{
    internal static readonly RouterVerifyOverviewModel Empty =
        new(false, null, 0, 0, 0, 0, 0, 0, [], [], []);

    internal static RouterVerifyOverviewModel Parse(JsonElement? payload)
    {
        if (payload is not { ValueKind: JsonValueKind.Object } root || !RouterJson.Boolean(root, "available"))
            return Empty;

        var daemonPid = RouterJson.Number(root, "daemonPid") is { } dp ? (int)dp : (int?)null;
        var counts = RouterJson.Field(root, "counts");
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
            slots.Add(new(
                SlotId: slotId,
                ShortLabel: ShortSlotName(slotId),
                EditorMode: RouterJson.Text(row, "editorMode"),
                State: RouterJson.Text(row, "state", "unknown"),
                LoadedChangeset: RouterJson.Number(row, "loadedChangeset") is { } cs ? (int)cs : null,
                PendingCount: RouterJson.Integer(row, "pendingCount"),
                EditorPid: RouterJson.Number(row, "editorPid") is { } pid ? (int)pid : null,
                EditorModeActive: RouterJson.Text(row, "editorModeActive"),
                EditorRamMb: RouterJson.Number(row, "editorRamMb"),
                EditorRunsSinceRestart: RouterJson.Integer(row, "editorRunsSinceRestart"),
                LeaseSubmissionId: RouterJson.Text(row, "leaseSubmissionId"),
                LeaseOwnerLabel: string.Join(" · ", ownerParts),
                LastError: RouterJson.Text(row, "lastError"),
                DirtySample: dirtySample));
        }

        var activeLines = RouterJson.Rows(root, "active")
            .Take(5)
            .Select(FormatSubmissionLine)
            .Where(line => line.Length > 0)
            .ToArray();
        var queuedLines = RouterJson.Rows(root, "queued")
            .Take(5)
            .Select(FormatSubmissionLine)
            .Where(line => line.Length > 0)
            .ToArray();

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
            ActiveLines: activeLines,
            QueuedLines: queuedLines);
    }

    internal static string ShortSlotName(string slotId)
    {
        if (slotId.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase) && slotId.Length > 11)
            return slotId[11..];
        var lastUnderscore = slotId.LastIndexOf('_');
        if (lastUnderscore >= 0 && lastUnderscore + 1 < slotId.Length && slotId.Length - lastUnderscore <= 5)
            return slotId[(lastUnderscore + 1)..];
        return slotId.Length > 6 ? slotId[..6] : slotId;
    }

    internal static string PillLabel(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" when slot.EditorMode == "on_demand_gui" && slot.EditorPid is null => $"{slot.ShortLabel} 待机",
        "clean" when slot.EditorModeActive == "batchmode" => $"{slot.ShortLabel} 就绪",
        "clean" => $"{slot.ShortLabel} 空闲",
        "leased" => $"{slot.ShortLabel} 验证",
        "reclaiming" => $"{slot.ShortLabel} 回收",
        "dirty_blocked" => $"{slot.ShortLabel} 待清",
        "offline" => $"{slot.ShortLabel} 离线",
        _ => $"{slot.ShortLabel} ?",
    };

    private static string ModeDisplay(string editorMode) => editorMode switch
    {
        "batchmode" => "后台常驻",
        "on_demand_gui" => "按需界面",
        "gui" => "界面模式",
        _ => editorMode,
    };

    private static string StateDisplay(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" when slot.EditorMode == "on_demand_gui" && slot.EditorPid is null => "待机（按需启动）",
        "clean" when slot.EditorModeActive == "batchmode" => "就绪（热待命）",
        "clean" => "空闲",
        "leased" => "验证中",
        "reclaiming" => "回收清理中",
        "dirty_blocked" => "待清（有未预期改动，已拦截保护）",
        "offline" => "离线",
        _ => slot.State,
    };

    internal static Color PillAccent(RouterVerifySlotView slot) => slot.State switch
    {
        "clean" => UiTokens.Positive,
        "leased" => UiTokens.Info,
        "reclaiming" => UiTokens.Warning,
        "dirty_blocked" => UiTokens.Warning,
        _ => UiTokens.Muted,
    };

    internal static string SlotTooltip(RouterVerifySlotView slot)
    {
        var lines = new List<string>
        {
            $"{slot.SlotId}  ·  {ModeDisplay(slot.EditorMode)}  ·  {StateDisplay(slot)}",
            $"基线 {(slot.LoadedChangeset is { } cs ? "cs:" + cs.ToString(CultureInfo.InvariantCulture) : "—")}  ·  {slot.PendingCount} pending",
        };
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
        if (slot.LeaseSubmissionId.Length > 0)
        {
            var who = slot.LeaseOwnerLabel.Length > 0 ? $"（{slot.LeaseOwnerLabel}）" : "";
            lines.Add($"租约 {slot.LeaseSubmissionId[..Math.Min(8, slot.LeaseSubmissionId.Length)]}{who}");
        }
        if (slot.DirtySample.Count > 0)
        {
            lines.Add("未清变更样例：" + string.Join("，", slot.DirtySample.Select(Path.GetFileName)));
        }
        if (slot.LastError.Length > 0)
            lines.Add("备注：" + slot.LastError);
        return string.Join(Environment.NewLine, lines);
    }

    internal string SummaryTooltip()
    {
        var lines = new List<string>
        {
            DaemonPid is { } pid ? $"Verify/Submit Router（守护 PID {pid}）" : "Verify/Submit Router（守护未报活）",
            $"排队 {Queued} · 执行 {Active} · 阻塞 {Blocked} · 已落库 {Completed} · 失败 {Failed}",
        };
        if (BranchLocks > 0) lines.Add($"分支串行签入锁占用：{BranchLocks}");
        if (ActiveLines.Count > 0)
        {
            lines.Add("");
            lines.Add("进行/阻塞中：");
            lines.AddRange(ActiveLines);
        }
        if (QueuedLines.Count > 0)
        {
            lines.Add("");
            lines.Add("排队中：");
            lines.AddRange(QueuedLines);
        }
        return string.Join(Environment.NewLine, lines);
    }

    internal string AccessibleSummary()
    {
        if (!Available) return "";
        var clean = Slots.Count(slot => slot.State == "clean");
        var leased = Slots.Count(slot => slot.State is "leased" or "reclaiming");
        var dirty = Slots.Count(slot => slot.State == "dirty_blocked");
        return $"验证池 {clean}/{Slots.Count} 就绪 · {leased} 验证 · {dirty} 待清 · 排队 {Queued} · 阻塞 {Blocked} · 完成 {Completed}";
    }

    private static string FormatSubmissionLine(JsonElement item)
    {
        var name = RouterJson.Text(item, "displayName");
        if (name.Length == 0)
        {
            var id = RouterJson.Text(item, "id");
            name = id.Length > 8 ? id[..8] : id;
        }
        var phase = RouterJson.Text(item, "phase");
        var slot = RouterJson.Text(item, "slotId");
        var files = RouterJson.Integer(item, "fileCount");
        var slotTag = slot.Length > 0 ? $" · {ShortSlotName(slot)}" : "";
        return $"• {name}（{phase}{slotTag} · {files} 文件）";
    }
}

/// <summary>Compact owner-drawn strip showing managed Verify/Submit Router slots and queue KPIs.</summary>
internal sealed class RouterVerifyStrip : Control
{
    private RouterVerifyOverviewModel _model = RouterVerifyOverviewModel.Empty;
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private readonly List<(RectangleF Bounds, string? SlotId, string Tooltip)> _regions = [];
    private string _pointerTooltip = "";
    private int _hoveredRegion = -1;

    internal event EventHandler<bool>? PointerTooltipChanged;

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

    internal void Update(JsonElement? overview)
    {
        var previousSlotId = _hoveredRegion >= 0 && _hoveredRegion < _regions.Count
            ? _regions[_hoveredRegion].SlotId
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
                _regions[_hoveredRegion] = _regions[_hoveredRegion] with { Tooltip = updatedTooltip };
                UpdatePointerTooltip(updatedTooltip, regionChanged: false);
                Invalidate();
                return;
            }
        }
        _hoveredRegion = -1;
        UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: false);
        Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var hit = -1;
        for (var i = 0; i < _regions.Count; i++)
        {
            if (_regions[i].Bounds.Contains(e.Location))
            {
                hit = i;
                break;
            }
        }
        var next = hit >= 0 ? _regions[hit].Tooltip : (_model.Available ? _model.SummaryTooltip() : "");
        var changed = hit != _hoveredRegion;
        _hoveredRegion = hit;
        UpdatePointerTooltip(next, changed);
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (_hoveredRegion != -1)
        {
            _hoveredRegion = -1;
            UpdatePointerTooltip(_model.Available ? _model.SummaryTooltip() : "", regionChanged: true);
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
        for (var i = 0; i < _model.Slots.Count; i++)
        {
            var slot = _model.Slots[i];
            var text = RouterVerifyOverviewModel.PillLabel(slot);
            var pillW = Math.Max(48f * s, MonitorStripPaint.MeasureWidth(g, text, pillFont) + 20f * s);
            if (cursor + pillW > slotMaxX) break;
            var rect = new RectangleF(cursor, pillY, pillW, pillH);
            UiPaint.Pill(g, rect, text, pillFont, RouterVerifyOverviewModel.PillAccent(slot), fill, s, dot: true);
            _regions.Add((rect, slot.SlotId, RouterVerifyOverviewModel.SlotTooltip(slot)));
            cursor += pillW + 5f * s;
        }

        if (right > kpiStart + 12f * s)
        {
            MonitorStripPaint.DrawKpiItems(g, kpiStart, right, 2f * s, Height - 4f * s, kpis, labelFont, valueFont, labelFont, s);
            _regions.Add((new RectangleF(kpiStart, 0, right - kpiStart, Height), null, _model.SummaryTooltip()));
        }
    }
}
