using System.ComponentModel;
using System.Drawing.Drawing2D;
using System.Globalization;
using System.Text.Json;

namespace ZGSTokenBar.App;

/// <summary>Live 4-row Verify/Submit Router board with 4-tier dark surface polish, 2-column KV drawer and short-screen fit.</summary>
internal sealed class RouterVerifyBoard : Control
{
    private const int HeaderLogical = 24;
    private const int HeaderGapLogical = 6;
    private const int OfflineBarLogical = 32;
    private const int SlotRowLogical = 40;
    private const int SlotGapLogical = 5;
    private const int DrawerLogical = 82;
    private const int QueuedBarLogical = 26;
    private const int QueuedGapLogical = 6;
    private const float MinSlotRowLogical = 20f;
    private const float MinSlotGapLogical = 2f;
    private const float MinDrawerLogical = 50f;
    private const float MinDrawerGapLogical = 2f;

    private enum RegionKind { Summary, SlotRow, DrawerAction, QueuedBar }
    private readonly record struct HitRegion(RectangleF Bounds, RegionKind Kind, RouterVerifySlotView? Slot, string Tooltip);

    private RouterVerifyOverviewModel _model = RouterVerifyOverviewModel.Empty;
    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);
    private readonly List<HitRegion> _regions = [];
    private RectangleF _expandedDrawerBounds;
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
                height += DrawerLogical + 3;
            if (_model.QueuedSubmissions.Count > 0)
                height += QueuedGapLogical + QueuedBarLogical;
            return height;
        }
    }

    internal float ComputeMinimumHeight(float scale)
    {
        var s = Math.Max(1f, scale);
        if (!_model.Available || _model.Slots.Count == 0)
            return (float)Math.Ceiling((HeaderLogical + HeaderGapLogical + OfflineBarLogical) * s);
        var slotCount = _model.Slots.Count;
        var hasExpanded = !string.IsNullOrEmpty(_expandedSlotId)
            && _model.Slots.Any(slot => string.Equals(slot.SlotId, _expandedSlotId, StringComparison.Ordinal));
        var logical = HeaderLogical + HeaderGapLogical
            + slotCount * MinSlotRowLogical
            + Math.Max(0, slotCount - 1) * MinSlotGapLogical
            + (hasExpanded ? MinDrawerGapLogical + MinDrawerLogical : 0f)
            + 2f;
        return (float)Math.Ceiling(logical * s);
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

    internal RectangleF GetExpandedDrawerBounds() => _expandedDrawerBounds;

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
            ToggleSlot(rowSlot.SlotId);
        else if (region.Kind == RegionKind.DrawerAction && region.Slot is { } actionSlot)
            InspectSlotQueueRequested?.Invoke(this, actionSlot);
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
        _expandedDrawerBounds = RectangleF.Empty;
        if (Width <= 8 || Height <= 8)
        {
            base.OnPaint(e);
            return;
        }

        UiPaint.PrepareQuality(g);
        var now = DateTimeOffset.UtcNow;
        var headerH = HeaderLogical * s;
        using var titleFont = new Font("Segoe UI", UiTokens.FontBody * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var kpiLabelFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var kpiValueFont = new Font("Segoe UI", 10.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var pillFont = new Font("Microsoft YaHei UI", 9.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var primaryFont = new Font("Microsoft YaHei UI", 10.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var secondaryFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var monoFont = CreateMonoFont(10.4f * s, FontStyle.Bold);
        using var drawerKeyFont = new Font("Microsoft YaHei UI", 9.5f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var drawerValFont = new Font("Microsoft YaHei UI", 9.8f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var linkFont = new Font("Microsoft YaHei UI", 9.8f * s, FontStyle.Bold, GraphicsUnit.Pixel);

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
            var barTop = headerH + HeaderGapLogical * s;
            var barH = Math.Max(18f * s, Math.Min(OfflineBarLogical * s, Height - barTop - 1f));
            var offlineRect = new RectangleF(0.5f, barTop, Math.Max(1f, Width - 1f), barH);
            UiPaint.CardShell(g, offlineRect, _palette.ElevatedRow, _palette.SubtleBorder, UiTokens.RadiusControl * s);
            TextRenderer.DrawText(g, "Verify/Submit Router 未连接或当前监视服务未启用验证池", secondaryFont,
                Rectangle.Round(RectangleF.Inflate(offlineRect, -10 * s, 0)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            base.OnPaint(e);
            return;
        }

        // Right-aligned header KPIs
        var ready = _model.Slots.Count(slot => slot.State == "clean" && !RouterVerifyOverviewModel.IsStandby(slot));
        var standby = _model.Slots.Count(RouterVerifyOverviewModel.IsStandby);
        var dirty = _model.Slots.Count(slot => slot.State == "dirty_blocked");
        var hotTotal = Math.Max(ready, _model.Slots.Count - standby);
        var kpis = new List<MonitorKpiItem>(4)
        {
            new("热备", $"{ready}/{hotTotal}", ready > 0 ? UiTokens.Positive : UiTokens.Muted),
        };
        if (_model.Active > 0) kpis.Add(new("执行", _model.Active.ToString(CultureInfo.InvariantCulture), UiTokens.Info));
        kpis.Add(new("排队", _model.Queued.ToString(CultureInfo.InvariantCulture), _model.Queued > 0 ? UiTokens.Accent : UiTokens.Muted));
        if (_model.Blocked > 0) kpis.Add(new("阻塞", _model.Blocked.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        else if (dirty > 0) kpis.Add(new("待清", dirty.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        else kpis.Add(new("完成", _model.Completed.ToString(CultureInfo.InvariantCulture), _model.Completed > 0 ? UiTokens.Positive : UiTokens.Muted));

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

        // P0 Responsive vertical budget: gracefully tighten rows & drawer when viewport is short (e.g. 1024x728 @ 1.5x).
        var headerGap = Height < ComputeMinimumHeight(s) ? 3f * s : HeaderGapLogical * s;
        var bodyTop = headerH + headerGap;
        var availBodyH = Math.Max(0f, Height - bodyTop - 1f);
        if (availBodyH < 12f)
        {
            base.OnPaint(e);
            return;
        }
        var slotCount = _model.Slots.Count;
        var hasExpanded = !string.IsNullOrEmpty(_expandedSlotId)
            && _model.Slots.Any(slot => string.Equals(slot.SlotId, _expandedSlotId, StringComparison.Ordinal));
        var showQueuedBar = _model.QueuedSubmissions.Count > 0;

        var rowH = SlotRowLogical * s;
        var gap = SlotGapLogical * s;
        var drawerH = hasExpanded ? DrawerLogical * s : 0f;
        var drawerGap = hasExpanded ? 3f * s : 0f;
        var queuedReserve = showQueuedBar ? (QueuedGapLogical + QueuedBarLogical) * s : 0f;

        var idealTotal = slotCount * rowH + Math.Max(0, slotCount - 1) * gap + drawerH + drawerGap + queuedReserve;
        if (idealTotal > availBodyH)
        {
            // First yield optional queued bar if space is tight (it stays visible in header KPI + tooltip).
            showQueuedBar = false;
            queuedReserve = 0f;
            var withoutQueued = slotCount * rowH + Math.Max(0, slotCount - 1) * gap + drawerH + drawerGap;
            if (withoutQueued > availBodyH)
            {
                var minGap = MinSlotGapLogical * s;
                var minDrawerGap = hasExpanded ? MinDrawerGapLogical * s : 0f;
                var minRowsAndDrawer = slotCount * MinSlotRowLogical * s + (hasExpanded ? MinDrawerLogical * s : 0f);
                var minGapsTotal = Math.Max(0, slotCount - 1) * minGap + minDrawerGap;

                if (availBodyH >= minRowsAndDrawer + minGapsTotal)
                {
                    var idealGapsTotal = Math.Max(0, slotCount - 1) * gap + drawerGap;
                    var idealRowsAndDrawer = slotCount * rowH + drawerH;
                    var t = Math.Clamp(
                        (availBodyH - (minRowsAndDrawer + minGapsTotal))
                        / Math.Max(1f, (idealRowsAndDrawer + idealGapsTotal) - (minRowsAndDrawer + minGapsTotal)),
                        0f, 1f);
                    gap = minGap + (gap - minGap) * t;
                    drawerGap = hasExpanded ? minDrawerGap + (drawerGap - minDrawerGap) * t : 0f;
                    var contentBudget = Math.Max(1f, availBodyH - Math.Max(0, slotCount - 1) * gap - drawerGap);
                    if (hasExpanded)
                    {
                        rowH = (MinSlotRowLogical + (SlotRowLogical - MinSlotRowLogical) * t) * s;
                        drawerH = Math.Max(MinDrawerLogical * s, contentBudget - slotCount * rowH);
                    }
                    else
                    {
                        rowH = Math.Min(SlotRowLogical * s, contentBudget / Math.Max(1, slotCount));
                    }
                }
                else
                {
                    // Ultra-compact fallback: allocate proportionally inside availBodyH so nothing can clip past Height.
                    gap = Math.Min(minGap, Math.Max(1f, availBodyH * 0.01f));
                    drawerGap = hasExpanded ? Math.Min(minDrawerGap, Math.Max(1f, gap)) : 0f;
                    var contentBudget = Math.Max(1f, availBodyH - Math.Max(0, slotCount - 1) * gap - drawerGap);
                    if (hasExpanded)
                    {
                        var totalWeight = slotCount * MinSlotRowLogical + MinDrawerLogical;
                        rowH = contentBudget * MinSlotRowLogical / totalWeight;
                        drawerH = Math.Max(1f, contentBudget - slotCount * rowH);
                    }
                    else
                    {
                        rowH = contentBudget / Math.Max(1, slotCount);
                    }
                }
            }
        }

        var y = bodyTop;
        var pillW = 74f * s;
        var pillH = Math.Max(1f, Math.Min(rowH - 2f, Math.Max(12f * s, Math.Min(rowH - 4f * s, 22f * s))));
        var rightMetricW = 76f * s;
        var chevronAreaW = 20f * s;
        var pointer = IsHandleCreated ? PointToClient(Cursor.Position) : new Point(-10000, -10000);
        var pointerInside = ClientRectangle.Contains(pointer);

        for (var i = 0; i < slotCount; i++)
        {
            var slot = _model.Slots[i];
            var expanded = string.Equals(_expandedSlotId, slot.SlotId, StringComparison.Ordinal);
            var rowRect = new RectangleF(0.5f, y, Math.Max(1f, Width - 1f), rowH);
            var accent = RouterVerifyOverviewModel.PillAccent(slot);
            var hovered = pointerInside && rowRect.Contains(pointer);
            var rowFill = expanded
                ? UiTokens.Mix(_palette.ElevatedRowHover, accent, .07f)
                : hovered
                    ? _palette.ElevatedRowHover
                    : _palette.ElevatedRow;
            var rowBorder = expanded
                ? accent.WithAlpha(150)
                : hovered
                    ? accent.WithAlpha(90)
                    : _palette.SubtleBorder;
            UiPaint.CardShell(g, rowRect, rowFill, rowBorder, UiTokens.RadiusControl * s);

            if (slot.State is "leased" or "reclaiming" or "dirty_blocked" || expanded)
            {
                var stripe = new RectangleF(rowRect.X + 1.5f * s, rowRect.Y + 7f * s, 2.5f * s, Math.Max(6f, rowRect.Height - 14f * s));
                using var stripeBrush = new SolidBrush(accent.WithAlpha(expanded ? 235 : 185));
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
            TextRenderer.DrawText(g, metricText, monoFont,
                new Rectangle((int)Math.Round(rightX), rowIntY, (int)Math.Round(rightMetricW), rowIntH),
                metricColor, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.VerticalCenter | TextFormatFlags.Right);

            DrawChevron(g, rowRect.Right - padX - chevronAreaW / 2f + 2f * s, rowRect.Y + rowH / 2f, expanded, hovered ? UiTokens.TextStrong : UiTokens.Muted, s);
            _regions.Add(new(rowRect, RegionKind.SlotRow, slot, RouterVerifyOverviewModel.SlotTooltip(slot, now)));
            y += rowH;

            if (expanded)
            {
                y += drawerGap;
                var drawerRect = new RectangleF(8f * s, y, Math.Max(1f, Width - 16f * s), drawerH);
                _expandedDrawerBounds = drawerRect;
                var drawerFill = _palette.InsetWell;
                UiPaint.CardShell(g, drawerRect, drawerFill, accent.WithAlpha(90), UiTokens.RadiusControl * s);

                var wellPadY = Math.Min(8f * s, drawerRect.Height * 0.16f);
                var wellStripe = new RectangleF(drawerRect.X + 1.5f * s, drawerRect.Y + wellPadY, 2.5f * s, Math.Max(4f, drawerRect.Height - wellPadY * 2f));
                using (var wb = new SolidBrush(accent.WithAlpha(165)))
                    UiPaint.FillRounded(g, wb, wellStripe, 1.5f * s);

                var kv = RouterVerifyOverviewModel.SlotDrawerFields(slot, now);
                var innerX = drawerRect.X + 11f * s;
                var innerW = Math.Max(40f, drawerRect.Width - 21f * s);
                var padTop = Math.Min(6f * s, Math.Max(2f * s, drawerH * 0.06f));
                var lineH = Math.Max(1f, (drawerH - padTop * 2f) / 3f);
                var keyW = 34f * s;

                // Row 1: 2-column Key-Value grid (Baseline | Runtime)
                var col1W = innerW * 0.42f;
                var col2X = innerX + col1W + 8f * s;
                var col2W = Math.Max(20f, innerW - col1W - 8f * s);
                var r1Y = drawerRect.Y + padTop;
                DrawKvCell(g, innerX, r1Y, col1W, lineH, keyW, kv.LeftKey, kv.LeftValue, drawerKeyFont, drawerValFont, UiTokens.TextSecondary);
                DrawKvCell(g, col2X, r1Y, col2W, lineH, keyW, kv.RightKey, kv.RightValue, drawerKeyFont, drawerValFont, UiTokens.TextSecondary);

                // Row 2: Full-width key-value (Active task / Dirty sample / Path)
                var r2Y = r1Y + lineH;
                DrawKvCell(g, innerX, r2Y, innerW, lineH, keyW, kv.DetailKey, kv.DetailValue, drawerKeyFont, drawerValFont, kv.DetailColor);

                // Row 3: Footer metadata + explicit drilldown pill button
                var r3Y = r2Y + lineH;
                var actionText = $"查看 {slot.ShortLabel} 队列与历史 →";
                var actionW = MonitorStripPaint.MeasureWidth(g, actionText, linkFont) + 16f * s;
                var actionH = Math.Min(lineH, 21f * s);
                var actionRect = new RectangleF(drawerRect.Right - 10f * s - actionW, r3Y + (lineH - actionH) / 2f, actionW, actionH);
                var actionHovered = pointerInside && actionRect.Contains(pointer);
                var actionBg = UiTokens.Mix(drawerFill, UiTokens.Accent, actionHovered ? .24f : .14f);
                UiPaint.CardShell(g, actionRect, actionBg, UiTokens.Accent.WithAlpha(actionHovered ? 210 : 125), 5f * s);
                TextRenderer.DrawText(g, actionText, linkFont, Rectangle.Round(actionRect),
                    actionHovered ? UiTokens.TextStrong : UiTokens.Accent,
                    TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
                _regions.Add(new(actionRect, RegionKind.DrawerAction, slot, $"切换到「队列与历史」并筛选 {slot.SlotId}"));

                var footerAvail = Math.Max(0, (int)Math.Floor(actionRect.X - innerX - 10f * s));
                if (footerAvail > 24)
                {
                    TextRenderer.DrawText(g, kv.FooterText, drawerKeyFont,
                        new Rectangle((int)Math.Round(innerX), (int)Math.Round(r3Y), footerAvail, (int)Math.Round(lineH)),
                        UiTokens.Muted, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                }

                y += drawerH;
            }

            if (i + 1 < slotCount) y += gap;
        }

        if (showQueuedBar && y + QueuedGapLogical * s + 18f * s <= Height)
        {
            y += QueuedGapLogical * s;
            var qH = Math.Min(QueuedBarLogical * s, Height - y - 1f);
            var qRect = new RectangleF(0.5f, y, Math.Max(1f, Width - 1f), qH);
            var qFill = UiTokens.Mix(_palette.ElevatedRow, UiTokens.Accent, .07f);
            UiPaint.CardShell(g, qRect, qFill, UiTokens.Accent.WithAlpha(85), UiTokens.RadiusControl * s);
            var qNames = string.Join("  ·  ", _model.QueuedSubmissions.Take(3).Select(sub => $"{sub.DisplayName}（{sub.FileCount} 文件）"));
            var more = _model.Queued > 3 ? $"  等 {_model.Queued} 项" : "";
            TextRenderer.DrawText(g, $"验证队列 ({_model.Queued})：{qNames}{more}", secondaryFont,
                Rectangle.Round(RectangleF.Inflate(qRect, -10 * s, 0)),
                UiTokens.TextSecondary, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            _regions.Add(new(qRect, RegionKind.QueuedBar, null, _model.SummaryTooltip(now)));
        }
        base.OnPaint(e);
    }

    private static void DrawKvCell(Graphics g, float x, float y, float width, float height, float keyW,
        string key, string value, Font keyFont, Font valFont, Color valColor)
    {
        var intY = (int)Math.Round(y);
        var intH = Math.Max(1, (int)Math.Round(height));
        TextRenderer.DrawText(g, key, keyFont,
            new Rectangle((int)Math.Round(x), intY, (int)Math.Round(keyW), intH),
            UiTokens.Muted, MonitorStripPaint.DrawFlags);
        var valX = x + keyW;
        var valW = Math.Max(12, (int)Math.Floor(width - keyW));
        TextRenderer.DrawText(g, value, valFont,
            new Rectangle((int)Math.Round(valX), intY, valW, intH),
            valColor, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
    }

    internal static Font CreateMonoFont(float pixelSize, FontStyle style = FontStyle.Regular)
    {
        try
        {
            var consolas = new Font("Consolas", pixelSize, style, GraphicsUnit.Pixel);
            if (string.Equals(consolas.Name, "Consolas", StringComparison.OrdinalIgnoreCase))
                return consolas;
            consolas.Dispose();
        }
        catch { }
        return new Font("Segoe UI", pixelSize, style, GraphicsUnit.Pixel);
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

/// <summary>Compact recent completions feed for the Router overview tab with crisp vector glyphs and explicit jump-to-history link.</summary>
internal sealed class RouterRecentFeed : Control
{
    private const int HeaderLogical = 24;
    private const int HeaderGapLogical = 6;
    internal const int MinimumFeedLogicalHeight = 52;

    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);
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
    internal int VisibleRowCount => _rowRegions.Count;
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
        if (Width <= 8 || Height <= 8)
        {
            base.OnPaint(e);
            return;
        }

        UiPaint.PrepareQuality(g);
        var headerH = Math.Min(HeaderLogical * s, Height);
        using var titleFont = new Font("Segoe UI", UiTokens.FontBody * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var badgeFont = new Font("Microsoft YaHei UI", 9.6f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var linkFont = new Font("Microsoft YaHei UI", 10f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var rowTitleFont = new Font("Microsoft YaHei UI", 10.6f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var tagFont = new Font("Microsoft YaHei UI", 9.4f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var monoFont = RouterVerifyBoard.CreateMonoFont(10f * s);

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
        var linkH = Math.Min(headerH, 22f * s);
        _viewAllBounds = new RectangleF(Math.Max(headingW + 16f * s, Width - linkW), (headerH - linkH) / 2f, linkW, linkH);
        if (_viewAllHovered)
        {
            UiPaint.CardShell(g, _viewAllBounds, UiTokens.Mix(surface, UiTokens.Accent, .16f), UiTokens.Accent.WithAlpha(115), 5f * s);
        }
        TextRenderer.DrawText(g, linkText, linkFont, Rectangle.Round(_viewAllBounds),
            _viewAllHovered ? UiTokens.TextStrong : UiTokens.Accent,
            TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);

        var headerGap = Height < (HeaderLogical + HeaderGapLogical + 20f) * s
            ? Math.Max(2f * s, Math.Min(HeaderGapLogical * s, Height - headerH - 18f * s))
            : HeaderGapLogical * s;
        var bodyTop = headerH + Math.Max(0f, headerGap);
        var bodyH = Math.Max(0f, Height - bodyTop);
        if (_items.Count == 0 || bodyH < 16f * s)
        {
            if (bodyH >= 16f * s)
            {
                TextRenderer.DrawText(g, "暂无近期完成记录", rowTitleFont,
                    new Rectangle(0, (int)Math.Round(bodyTop), Width, (int)Math.Round(bodyH)),
                    UiTokens.Muted, TextFormatFlags.SingleLine | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
            }
            base.OnPaint(e);
            return;
        }

        var maxTarget = Math.Min(5, _items.Count);
        var desiredRowH = Math.Clamp(bodyH / Math.Max(1, maxTarget), 20f * s, 34f * s);
        var visibleCount = Math.Min(maxTarget, Math.Max(1, (int)Math.Floor(bodyH / desiredRowH)));
        var rowH = Math.Min(34f * s, bodyH / visibleCount);

        using var dividerPen = new Pen(UiTokens.Mix(surface, Color.White, .055f), 1f);
        var durationW = 58f * s;
        var slotW = 34f * s;
        var iconW = 20f * s;

        for (var i = 0; i < visibleCount; i++)
        {
            var item = _items[i];
            var y = bodyTop + i * rowH;
            var rowRect = new RectangleF(0, y, Width, rowH);
            if (i == _hoveredRow)
            {
                using var hoverBrush = new SolidBrush(_palette.ElevatedRow);
                UiPaint.FillRounded(g, hoverBrush, RectangleF.Inflate(rowRect, 0, -1f * s), 4f * s);
            }
            if (i > 0) g.DrawLine(dividerPen, 4f * s, y, Width - 4f * s, y);

            var intY = (int)Math.Round(y);
            var intH = (int)Math.Round(rowH);
            DrawOutcomeGlyph(g, 4f * s + iconW / 2f, y + rowH / 2f, item.Icon, item.Accent, s);

            var durX = Width - 6f * s - durationW;
            TextRenderer.DrawText(g, item.DurationText, monoFont,
                new Rectangle((int)Math.Round(durX), intY, (int)Math.Round(durationW), intH),
                UiTokens.TextSecondary, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.Right | TextFormatFlags.VerticalCenter);

            var rightCursor = durX - 6f * s;
            if (item.SourceTag.Length > 0)
            {
                var sW = Math.Max(slotW, MonitorStripPaint.MeasureWidth(g, item.SourceTag, monoFont) + 4f * s);
                rightCursor -= sW;
                TextRenderer.DrawText(g, item.SourceTag, monoFont,
                    new Rectangle((int)Math.Round(rightCursor), intY, (int)Math.Round(sW), intH),
                    UiTokens.Muted, TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
                rightCursor -= 6f * s;
            }

            if (item.TagText.Length > 0)
            {
                var tagW = Math.Max(52f * s, MonitorStripPaint.MeasureWidth(g, item.TagText, tagFont) + 14f * s);
                var tagH = Math.Max(1f, Math.Min(rowH - 6f * s, 20f * s));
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
