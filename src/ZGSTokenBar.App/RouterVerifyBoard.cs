using System.ComponentModel;
using System.Drawing.Drawing2D;
using System.Globalization;

namespace ZGSTokenBar.App;

// Each control owns a bounded font set. Drop it on scale changes, not on every pointer move.
internal abstract class RouterOverviewControl : Control
{
    private readonly Dictionary<(float Pixels, FontStyle Style, bool Mono), Font> _fonts = [];
    private float _fontScale;

    protected Font Face(float pixels, FontStyle style = FontStyle.Regular, bool mono = false)
    {
        var scale = RouterVisualGeometry.Scale(this);
        if (Math.Abs(scale - _fontScale) > .001f)
        {
            ClearFonts();
            _fontScale = scale;
        }
        var key = (pixels, style, mono);
        if (!_fonts.TryGetValue(key, out var font))
        {
            font = mono ? RouterVerifyBoard.CreateMonoFont(pixels * scale, style)
                : new Font("Microsoft YaHei UI", pixels * scale, style, GraphicsUnit.Pixel);
            _fonts.Add(key, font);
        }
        return font;
    }

    private void ClearFonts()
    {
        foreach (var font in _fonts.Values) font.Dispose();
        _fonts.Clear();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) ClearFonts();
        base.Dispose(disposing);
    }
}

internal sealed class RouterVerifyBoard : RouterOverviewControl
{
    private const int HeaderLogical = 24;
    private const int HeaderGapLogical = 6;
    private const int SlotRowLogical = 34;
    private const int SlotGapLogical = 6;
    private const int DrawerLogical = 82;
    private const int QueuedBarLogical = 26;
    private const int QueuedGapLogical = 6;
    private const float MinSlotRowLogical = 28f;
    private const float MinSlotGapLogical = 2f;
    private const float MinDrawerLogical = 50f;
    private const float MinDrawerGapLogical = 2f;

    private enum RegionKind { Summary, SlotRow, DrawerAction, QueuedBar, Recent }
    private readonly record struct HitRegion(RectangleF Bounds, RegionKind Kind, RouterVerifySlotView? Slot, string Tooltip);

    private RouterVerifyOverviewModel _model = RouterVerifyOverviewModel.Empty;
    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);
    private readonly List<HitRegion> _regions = [];
    private RectangleF _expandedDrawerBounds;
    private string? _expandedSlotId;
    private string _pointerTooltip = "";
    private int _hoveredIndex = -1;

    internal event EventHandler<bool>? PointerTooltipChanged;
    internal event EventHandler? LayoutHeightChanged;
    internal event EventHandler<RouterVerifySlotView>? InspectSlotQueueRequested;

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVerifyOverviewModel Model => _model;

    internal string? ExpandedSlotId => _expandedSlotId;
    internal string PointerTooltip => _pointerTooltip;

    private int Columns => _model.Slots.Count > 1 && Width >= 460 * RouterVisualGeometry.Scale(this) ? 2 : 1;
    private int RowCount => (_model.Slots.Count + Columns - 1) / Columns;
    internal int DesiredLogicalHeight
    {
        get
        {
            if (!_model.Available || _model.Slots.Count == 0)
                return HeaderLogical;
            var rows = RowCount;
            var height = HeaderLogical + HeaderGapLogical + rows * SlotRowLogical + Math.Max(0, rows - 1) * SlotGapLogical;
            if (!string.IsNullOrEmpty(_expandedSlotId) && _model.Slots.Any(s => string.Equals(s.SlotId, _expandedSlotId, StringComparison.Ordinal)))
                height += DrawerLogical + 3;
            if (_model.QueuedSubmissions.Count > 0)
                height += QueuedGapLogical + QueuedBarLogical;
            if (_model.RecentSubmissions.Count > 0) height += 28;
            return height;
        }
    }

    internal float ComputeMinimumHeight(float scale)
    {
        var s = Math.Max(1f, scale);
        if (!_model.Available || _model.Slots.Count == 0)
            return (float)Math.Ceiling(HeaderLogical * s);
        var rows = RowCount;
        var hasExpanded = !string.IsNullOrEmpty(_expandedSlotId)
            && _model.Slots.Any(slot => string.Equals(slot.SlotId, _expandedSlotId, StringComparison.Ordinal));
        var logical = HeaderLogical + HeaderGapLogical
            + rows * MinSlotRowLogical
            + Math.Max(0, rows - 1) * MinSlotGapLogical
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

    internal void Update(RouterVerifyOverviewModel model)
    {
        _model = model;
        if (!string.IsNullOrEmpty(_expandedSlotId)
            && (!_model.Available || _model.Slots.All(s => !string.Equals(s.SlotId, _expandedSlotId, StringComparison.Ordinal))))
        {
            _expandedSlotId = null;
        }
        AccessibleDescription = _model.Available ? _model.AccessibleSummary() : "Verify/Submit Router 未连接";
        RefreshHoverTooltip();
        Invalidate();
    }

    internal void ToggleSlot(string slotId)
    {
        if (!_model.Available || _model.Slots.All(s => !string.Equals(s.SlotId, slotId, StringComparison.Ordinal)))
            return;
        _expandedSlotId = string.Equals(_expandedSlotId, slotId, StringComparison.Ordinal) ? null : slotId;
        LayoutHeightChanged?.Invoke(this, EventArgs.Empty);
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
        var titleFont = Face(12, FontStyle.Bold);
        var kpiLabelFont = Face(10.5f);
        var kpiValueFont = Face(11.5f, FontStyle.Bold);
        var pillFont = Face(11, FontStyle.Bold);
        var primaryFont = Face(11.5f, FontStyle.Bold);
        var secondaryFont = Face(11);
        var monoFont = Face(11.5f, FontStyle.Bold, mono: true);
        var drawerKeyFont = Face(10.5f);
        var drawerValFont = Face(10.5f);
        var linkFont = Face(10.5f, FontStyle.Bold);

        const string heading = "验证提交池";
        var headingW = MonitorStripPaint.MeasureWidth(g, heading, titleFont);
        TextRenderer.DrawText(g, heading, titleFont,
            new Rectangle(0, 0, headingW + (int)(6 * s), (int)Math.Round(headerH)),
            UiTokens.TextStrong, MonitorStripPaint.DrawFlags);

        if (!_model.Available || _model.Slots.Count == 0)
        {
            TextRenderer.DrawText(g, _model.Available ? "暂无槽位" : "未连接或未启用", secondaryFont,
                new Rectangle(headingW + (int)(10 * s), 0, Width - headingW - (int)(12 * s), (int)Math.Round(headerH)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags);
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
            new("就绪", $"{ready}/{hotTotal}", ready > 0 ? UiTokens.Positive : UiTokens.Muted),
        };
        if (_model.Active > 0) kpis.Add(new("执行", _model.Active.ToString(CultureInfo.InvariantCulture), UiTokens.Info));
        kpis.Add(new("排队", _model.Queued.ToString(CultureInfo.InvariantCulture), _model.Queued > 0 ? UiTokens.Accent : UiTokens.Muted));
        if (_model.Blocked > 0) kpis.Add(new("阻塞", _model.Blocked.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        if (dirty > 0) kpis.Add(new("待清", dirty.ToString(CultureInfo.InvariantCulture), UiTokens.Negative));
        if (standby > 0) kpis.Add(new("待机", standby.ToString(CultureInfo.InvariantCulture), UiTokens.Muted));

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
        var cols = Columns;
        var rows = RowCount;
        var expandedSlot = _model.Slots.FirstOrDefault(slot => slot.SlotId == _expandedSlotId);
        var drawerGap = expandedSlot is not null ? MinDrawerGapLogical * s : 0f;
        var minDrawer = expandedSlot is null ? 0 : MinDrawerLogical * s;
        var minRows = rows * MinSlotRowLogical * s + Math.Max(0, rows - 1) * MinSlotGapLogical * s;
        var showQueuedBar = _model.QueuedSubmissions.Count > 0 &&
            availBodyH >= minRows + minDrawer + drawerGap + (QueuedGapLogical + QueuedBarLogical) * s;
        var height = availBodyH - (showQueuedBar ? (QueuedGapLogical + QueuedBarLogical) * s : 0);
        var showRecent = _model.RecentSubmissions.Count > 0 && height >= minRows + minDrawer + drawerGap + 28 * s;
        if (showRecent) height -= 28 * s;
        var drawerH = expandedSlot is null ? 0 : Math.Min(DrawerLogical * s,
            Math.Max(Math.Min(minDrawer, height * .46f), height - minRows - drawerGap));
        var gap = height >= (rows * SlotRowLogical + (rows - 1) * SlotGapLogical) * s + drawerH + drawerGap
            ? SlotGapLogical * s : MinSlotGapLogical * s;
        var rowH = Math.Max(1, Math.Min(SlotRowLogical * s, (height - drawerH - drawerGap - (rows - 1) * gap) / rows));
        var colGap = SlotGapLogical * s;
        var tileW = (Width - 1f - (cols - 1) * colGap) / cols;
        var y = bodyTop;
        var pointer = IsHandleCreated ? PointToClient(Cursor.Position) : new Point(-10000, -10000);
        var pointerInside = ClientRectangle.Contains(pointer);

        for (var row = 0; row < rows; row++)
        {
            var expandRow = false;
            for (var col = 0; col < cols; col++)
            {
                var i = row * cols + col;
                if (i >= _model.Slots.Count) break;
                var item = _model.Slots[i];
                var expanded = item == expandedSlot;
                expandRow |= expanded;
                var tile = new RectangleF(.5f + col * (tileW + colGap), y, tileW, rowH);
                var accent = RouterVerifyOverviewModel.PillAccent(item);
                var hovered = pointerInside && tile.Contains(pointer);
                var fill = expanded ? UiTokens.Mix(_palette.ElevatedRowHover, accent, .07f)
                    : hovered ? _palette.ElevatedRowHover : _palette.ElevatedRow;
                var border = expanded || hovered ? accent.WithAlpha(expanded ? 170 : 98) : _palette.SubtleBorder;
                UiPaint.CardShell(g, tile, fill, border, UiTokens.RadiusControl * s);

                var lineH = rowH;
                var pillH = Math.Min(lineH, 20 * s);
                var pill = new RectangleF(tile.Left + 8 * s, y + (lineH - pillH) / 2f, 72 * s, pillH);
                UiPaint.Pill(g, pill, RouterVerifyOverviewModel.PillLabel(item), pillFont, accent, fill, s, dot: true);
                var (metric, color) = RouterVerifyOverviewModel.SlotRightMetric(item, now);
                var metricBox = new RectangleF(tile.Right - 104 * s, y, 78 * s, lineH);
                TextRenderer.DrawText(g, metric, monoFont, Rectangle.Round(metricBox), color,
                    MonitorStripPaint.DrawFlags | TextFormatFlags.Right | TextFormatFlags.EndEllipsis);
                DrawChevron(g, tile.Right - 13 * s, y + lineH / 2, expanded, hovered ? UiTokens.TextStrong : UiTokens.Muted, s);
                var caption = new RectangleF(pill.Right + 6 * s, y, Math.Max(0, metricBox.Left - pill.Right - 8 * s), lineH);
                var quiet = item.State == "clean";
                TextRenderer.DrawText(g, RouterVerifyOverviewModel.SlotCaption(item), quiet ? secondaryFont : primaryFont,
                    Rectangle.Round(caption), quiet ? UiTokens.TextSecondary : UiTokens.TextStrong,
                    MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                _regions.Add(new(tile, RegionKind.SlotRow, item, RouterVerifyOverviewModel.SlotTooltip(item, now)));
            }
            y += rowH;
            if (expandRow && expandedSlot is { } slot)
            {
                var accent = RouterVerifyOverviewModel.PillAccent(slot);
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
                _regions.Add(new(actionRect, RegionKind.DrawerAction, slot, $"查看 {slot.SlotId} 的队列和历史"));

                var footerAvail = Math.Max(0, (int)Math.Floor(actionRect.X - innerX - 10f * s));
                if (footerAvail > 24)
                {
                    TextRenderer.DrawText(g, kv.FooterText, drawerKeyFont,
                        new Rectangle((int)Math.Round(innerX), (int)Math.Round(r3Y), footerAvail, (int)Math.Round(lineH)),
                        UiTokens.Muted, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                }

                y += drawerH;
            }

            if (row + 1 < rows) y += gap;
        }

        if (showQueuedBar && y + QueuedGapLogical * s + 18f * s <= Height)
        {
            y += QueuedGapLogical * s;
            var qH = Math.Min(QueuedBarLogical * s, Height - y - 1f);
            var qRect = new RectangleF(0.5f, y, Math.Max(1f, Width - 1f), qH);
            var qFill = UiTokens.Mix(_palette.ElevatedRow, UiTokens.Accent, .07f);
            UiPaint.CardShell(g, qRect, qFill, UiTokens.Accent.WithAlpha(85), UiTokens.RadiusControl * s);
            var qNames = string.Join("   ·   ", _model.QueuedSubmissions.Take(2).Select(sub => sub.DisplayName));
            var more = _model.Queued > 2 ? $"  +{_model.Queued - 2}" : "";
            TextRenderer.DrawText(g, $"待验证    {qNames}{more}", secondaryFont,
                Rectangle.Round(RectangleF.Inflate(qRect, -10 * s, 0)),
                UiTokens.TextSecondary, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            _regions.Add(new(qRect, RegionKind.QueuedBar, null, _model.SummaryTooltip(now)));
            y += qH;
        }
        if (showRecent)
        {
            var top = y + 4 * s;
            var labelWidth = 58 * s;
            var entries = Math.Min(Width < 480 * s ? 1 : 2, _model.RecentSubmissions.Count);
            var entryWidth = (Width - labelWidth) / entries;
            TextRenderer.DrawText(g, "最近验证", secondaryFont, Rectangle.Round(new RectangleF(0, top, labelWidth, 24 * s)),
                UiTokens.Muted, MonitorStripPaint.DrawFlags);
            for (var i = 0; i < entries; i++)
            {
                var result = RouterVerifyOverviewModel.ToRecentItem(_model.RecentSubmissions[i]);
                var rect = new RectangleF(labelWidth + i * entryWidth, top, entryWidth, 24 * s);
                var tagWidth = Math.Min(entryWidth * .43f, MonitorStripPaint.MeasureWidth(g, result.TagText, pillFont) + 14 * s);
                var tag = new RectangleF(rect.X + 4 * s, top + 2 * s, tagWidth, 20 * s);
                UiPaint.Pill(g, tag, result.TagText, pillFont, result.TagColor, surface, s, dot: false);
                TextRenderer.DrawText(g, result.Title, secondaryFont,
                    Rectangle.Round(new RectangleF(tag.Right + 6 * s, top, Math.Max(1, rect.Right - tag.Right - 10 * s), rect.Height)),
                    UiTokens.TextSecondary, MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
                _regions.Add(new(rect, RegionKind.Recent, null, result.Tooltip));
            }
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
