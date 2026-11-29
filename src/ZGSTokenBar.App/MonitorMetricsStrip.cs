using System.ComponentModel;
using System.Drawing.Drawing2D;
using System.Globalization;

namespace ZGSTokenBar.App;

internal readonly record struct IntakeOverviewMetrics(
    bool CountsKnown,
    int InFlight,
    int PendingReview,
    int ProtectedArchive,
    int Unconfirmed,
    int TodayHistory,
    bool HasTimedHistory,
    int ClosedHistory,
    string FallbackMessage,
    bool Chinese);

internal readonly record struct MonitorKpiItem(
    string Label,
    string Value,
    Color ValueColor,
    string? Suffix = null,
    Color? SuffixColor = null);

internal static class MonitorStripPaint
{
    internal const TextFormatFlags MeasureFlags = TextFormatFlags.SingleLine | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix;
    internal const TextFormatFlags DrawFlags = MeasureFlags | TextFormatFlags.VerticalCenter | TextFormatFlags.Left;
    private const TextFormatFlags DrawEllipsisFlags = DrawFlags | TextFormatFlags.EndEllipsis;

    internal static int MeasureWidth(Graphics g, string text, Font font) =>
        string.IsNullOrEmpty(text)
            ? 0
            : TextRenderer.MeasureText(g, text, font, new Size(int.MaxValue, int.MaxValue), MeasureFlags).Width + 1;

    internal static RectangleF DrawInsetCard(Graphics g, Control owner, RouterVisualPalette palette, float scale)
    {
        var surface = owner.Parent?.BackColor ?? palette.Surface;
        g.Clear(surface);
        UiPaint.PrepareQuality(g);
        var bounds = new RectangleF(0.5f, 0.5f, Math.Max(1f, owner.Width - 1f), Math.Max(1f, owner.Height - 1f));
        var fill = UiTokens.Mix(surface, Color.White, .032f);
        var border = UiTokens.Border(surface);
        UiPaint.CardShell(g, bounds, fill, border, UiTokens.RadiusControl * scale);
        return bounds;
    }

    internal static float DrawKpiItems(
        Graphics g,
        float startX,
        float maxX,
        float y,
        float height,
        IReadOnlyList<MonitorKpiItem> items,
        Font labelFont,
        Font valueFont,
        Font suffixFont,
        float scale)
    {
        if (items.Count == 0 || maxX <= startX) return startX;
        var labelGap = 4f * scale;
        var suffixGap = 4f * scale;
        var measured = new (MonitorKpiItem Item, int LabelW, int ValueW, int SuffixW, float TotalW)[items.Count];
        var sumW = 0f;
        for (var i = 0; i < items.Count; i++)
        {
            var item = items[i];
            var lw = MeasureWidth(g, item.Label, labelFont);
            var vw = MeasureWidth(g, item.Value, valueFont);
            var sw = MeasureWidth(g, item.Suffix ?? "", suffixFont);
            var total = lw + labelGap + vw + (sw > 0 ? suffixGap + sw : 0);
            measured[i] = (item, lw, vw, sw, total);
            sumW += total;
        }

        var dividerCount = Math.Max(0, items.Count - 1);
        var halfGap = 10f * scale;
        var dividerStep = halfGap * 2 + 1f;
        var available = maxX - startX;
        if (dividerCount > 0 && sumW + dividerCount * dividerStep > available)
        {
            halfGap = Math.Max(4f * scale, (available - sumW - dividerCount) / (2f * dividerCount));
            dividerStep = halfGap * 2 + 1f;
        }

        var rowY = (int)Math.Round(y);
        var rowH = Math.Max(1, (int)Math.Round(height));
        var cursor = startX;
        using var dividerPen = new Pen(UiPalette.Slate700, 1f);
        for (var i = 0; i < measured.Length; i++)
        {
            if (i > 0)
            {
                var dx = cursor + halfGap;
                if (dx >= maxX - 8f * scale) break;
                g.DrawLine(dividerPen, dx, y + height * .22f, dx, y + height * .78f);
                cursor += dividerStep;
            }
            if (cursor >= maxX) break;
            var entry = measured[i];
            var remaining = (int)Math.Max(0, Math.Floor(maxX - cursor));
            if (remaining < 12) break;

            var labelW = Math.Min(entry.LabelW, remaining);
            TextRenderer.DrawText(g, entry.Item.Label, labelFont,
                new Rectangle((int)Math.Round(cursor), rowY, labelW, rowH), UiTokens.Muted,
                entry.LabelW <= remaining ? DrawFlags : DrawEllipsisFlags);
            cursor += labelW + labelGap;

            remaining = (int)Math.Max(0, Math.Floor(maxX - cursor));
            if (remaining < 4) break;
            var valueW = Math.Min(entry.ValueW, remaining);
            TextRenderer.DrawText(g, entry.Item.Value, valueFont,
                new Rectangle((int)Math.Round(cursor), rowY, valueW, rowH), entry.Item.ValueColor,
                entry.ValueW <= remaining ? DrawFlags : DrawEllipsisFlags);
            cursor += valueW;

            if (entry.SuffixW > 0)
            {
                cursor += suffixGap;
                remaining = (int)Math.Max(0, Math.Floor(maxX - cursor));
                if (remaining > 6)
                {
                    var suffixW = Math.Min(entry.SuffixW, remaining);
                    TextRenderer.DrawText(g, entry.Item.Suffix, suffixFont,
                        new Rectangle((int)Math.Round(cursor), rowY, suffixW, rowH),
                        entry.Item.SuffixColor ?? UiTokens.TextSecondary,
                        entry.SuffixW <= remaining ? DrawFlags : DrawEllipsisFlags);
                    cursor += suffixW;
                }
            }
        }
        return cursor;
    }
}

/// <summary>Slot timing and cross-project overlap for the selected Router history.</summary>
internal sealed class RouterHistoryMetricsStrip : Control
{
    private RouterDailyThroughput _data = new(0, 0, 0, null, "", "");
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);
    private bool _compact;
    private RectangleF _warningBadgeBounds;
    private bool _warningBadgeHovered;
    private Point? _lastMouseLocation;
    private string _lastPointerTooltip = "";

    internal event EventHandler? ZeroEditorScriptsClicked;
    internal event EventHandler<bool>? PointerTooltipChanged;

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterDailyThroughput Data => _data;

    internal RectangleF WarningBadgeBounds => _warningBadgeBounds;

    internal int DesiredLogicalHeight => _data.HasDurations
        ? (_compact ? 28 : 55)
        : (_data.TotalProcessed > 0 || _data.HasAnyHistory ? 28 : 0);

    internal string PointerTooltip => _warningBadgeHovered && _data.SlotDetails is { } slots
        ? slots.WithoutCliTooltip : AccessibleDescription ?? "";

    internal RouterHistoryMetricsStrip()
    {
        AccessibleName = "历史处理统计";
        Margin = new Padding(0, 0, 0, 4);
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }

    internal void ActivateZeroEditorFilter()
    {
        if (_data.ZeroEditorScriptCount > 0) ZeroEditorScriptsClicked?.Invoke(this, EventArgs.Empty);
    }

    internal void Update(RouterDailyThroughput data, bool compact, string accessibleDescription)
    {
        _data = data;
        _compact = compact;
        if (data.ZeroEditorScriptCount <= 0)
        {
            _warningBadgeBounds = RectangleF.Empty;
            _warningBadgeHovered = false;
            Cursor = Cursors.Default;
        }
        Text = data.SummaryText;
        AccessibleDescription = accessibleDescription;
        NotifyTooltipChanged(regionChanged: false);
        Invalidate();
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        BackColor = Parent?.BackColor ?? palette.Surface;
        Invalidate();
    }

    private void NotifyTooltipChanged(bool regionChanged)
    {
        var current = PointerTooltip;
        if (!regionChanged && string.Equals(current, _lastPointerTooltip, StringComparison.Ordinal)) return;
        _lastPointerTooltip = current;
        PointerTooltipChanged?.Invoke(this, regionChanged);
    }

    private void SyncBadgeHoverAfterPaint(RectangleF previousBadgeBounds)
    {
        if (previousBadgeBounds.IsEmpty || !_warningBadgeHovered) return;
        _warningBadgeHovered = false;
        if (IsHandleCreated) BeginInvoke(NotifyPaintHoverChange);
    }

    private void SyncBadgeHoverState(Point point)
    {
        var hit = _data.ZeroEditorScriptCount > 0 && !_warningBadgeBounds.IsEmpty && _warningBadgeBounds.Contains(point);
        if (hit == _warningBadgeHovered) return;
        _warningBadgeHovered = hit;
        if (IsHandleCreated) BeginInvoke(NotifyPaintHoverChange);
    }

    private void NotifyPaintHoverChange()
    {
        if (IsDisposed || Disposing) return;
        Cursor = _warningBadgeHovered ? Cursors.Hand : Cursors.Default;
        NotifyTooltipChanged(regionChanged: true);
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        _lastMouseLocation = e.Location;
        var hit = _data.ZeroEditorScriptCount > 0 && !_warningBadgeBounds.IsEmpty && _warningBadgeBounds.Contains(e.Location);
        if (hit != _warningBadgeHovered)
        {
            _warningBadgeHovered = hit;
            Cursor = hit ? Cursors.Hand : Cursors.Default;
            NotifyTooltipChanged(regionChanged: true);
            Invalidate(Rectangle.Ceiling(RectangleF.Inflate(_warningBadgeBounds, 2f, 2f)));
        }
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        _lastMouseLocation = null;
        if (_warningBadgeHovered)
        {
            _warningBadgeHovered = false;
            Cursor = Cursors.Default;
            NotifyTooltipChanged(regionChanged: true);
            Invalidate();
        }
    }

    protected override void OnMouseClick(MouseEventArgs e)
    {
        base.OnMouseClick(e);
        if (e.Button == MouseButtons.Left && _data.ZeroEditorScriptCount > 0
            && !_warningBadgeBounds.IsEmpty && _warningBadgeBounds.Contains(e.Location))
        {
            ZeroEditorScriptsClicked?.Invoke(this, EventArgs.Empty);
        }
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        var s = RouterVisualGeometry.Scale(this);
        var previousBadgeBounds = _warningBadgeBounds;
        _warningBadgeBounds = RectangleF.Empty;
        MonitorStripPaint.DrawInsetCard(g, this, _palette, s);
        if (DesiredLogicalHeight == 0 || Width <= 24 || Height <= 10)
        {
            SyncBadgeHoverAfterPaint(previousBadgeBounds);
            return;
        }

        var padX = 10f * s;
        var left = padX;
        var right = Width - padX;
        using var labelFont = new Font(Font.FontFamily, 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var valueFont = new Font(Font.FontFamily, 10.5f * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var captionFont = new Font(Font.FontFamily, 9.8f * s, FontStyle.Regular, GraphicsUnit.Pixel);

        var isSingleDay = _data.RangeKind != RouterHistoryRangeKind.All;
        var dayLabel = _data.RangeKind == RouterHistoryRangeKind.Today
            ? "今日"
            : (_data.RangeDate.Length == 10 ? _data.RangeDate[5..] : _data.RangeDate);

        if (isSingleDay && _data.TotalProcessed == 0)
        {
            SyncBadgeHoverAfterPaint(previousBadgeBounds);
            var emptyItems = new MonitorKpiItem[]
            {
                new(dayLabel, "0 条", UiTokens.Muted),
                new("状态", "暂无已结束任务", UiTokens.Muted),
            };
            DrawCompactStripRow(g, left, right, emptyItems, "点「全部」看历史均值", labelFont, valueFont, captionFont, s);
            return;
        }

        var avgText = _data.AveragePerActiveDay?.ToString("0.#", CultureInfo.InvariantCulture) ?? "0";
        if (!_data.HasDurations)
        {
            SyncBadgeHoverAfterPaint(previousBadgeBounds);
            var compactItems = new List<MonitorKpiItem>(3);
            if (isSingleDay)
            {
                compactItems.Add(new(dayLabel, string.Create(CultureInfo.InvariantCulture, $"{_data.TotalProcessed:N0} 条"), UiTokens.TextStrong));
                if (_data.SelectedCompleted > 0 || _data.SelectedFailed > 0)
                {
                    compactItems.Add(new("成功", string.Create(CultureInfo.InvariantCulture, $"{_data.SelectedCompleted:N0}"), UiTokens.Positive));
                    compactItems.Add(new("失败", string.Create(CultureInfo.InvariantCulture, $"{_data.SelectedFailed:N0}"),
                        _data.SelectedFailed > 0 ? UiTokens.Negative : UiTokens.Muted));
                }
            }
            else
            {
                compactItems.Add(new("日均", string.Create(CultureInfo.InvariantCulture, $"{avgText} 条/天"), UiTokens.Info));
                compactItems.Add(new("活跃", string.Create(CultureInfo.InvariantCulture, $"{_data.ActiveDays:N0} 天"), UiTokens.TextSecondary));
                compactItems.Add(new("累计", string.Create(CultureInfo.InvariantCulture, $"{_data.TotalProcessed:N0} 条"), UiTokens.TextSecondary));
            }
            DrawCompactStripRow(g, left, right, compactItems, isSingleDay ? "悬停查看近14日明细" : "悬停查看每日明细", labelFont, valueFont, captionFont, s);
            return;
        }

        // Row 1: Scoped KPIs + right badge
        var (cleanup, other) = RouterTaskPresentation.SplitOverhead(_data.TotalRouterOverheadSeconds, _data.TotalCleanupSeconds);
        var otherOccupied = other + _data.TotalNonEditorScriptSeconds;
        var unmeasured = Math.Max(0d, _data.TotalUnmeasuredSeconds);
        var hasUnmeasured = unmeasured > 0.05;
        var kpis = new MonitorKpiItem[]
        {
            new("槽位总占用", RouterTaskPresentation.FormatSlotDuration(_data.TotalOccupiedSeconds), UiTokens.Info),
            new("Editor 实际执行", _data.MeasuredCount > 0 ? RouterTaskPresentation.FormatSlotDuration(_data.TotalEditorActiveSeconds) : "—", UiTokens.Positive),
            new("清理等待", RouterTaskPresentation.FormatSlotDuration(cleanup), UiTokens.Warning),
            new("其他占用", RouterTaskPresentation.FormatSlotDuration(otherOccupied), UiPalette.Indigo300),
        };
        var kpiRight = right;
        if (_data.ZeroEditorScriptCount > 0)
        {
            var badgeText = string.Create(CultureInfo.InvariantCulture, $"未见 CLI {_data.ZeroEditorScriptCount:N0} 条");
            var size = UiPaint.PillSize(badgeText, captionFont, s);
            var badgeH = Math.Min(18f * s, size.Height);
            var badgeY = _compact ? (Height - badgeH) / 2f : 3f * s;
            _warningBadgeBounds = new(right - size.Width, badgeY, size.Width, badgeH);
            if (_lastMouseLocation is { } pt && previousBadgeBounds != _warningBadgeBounds)
                SyncBadgeHoverState(pt);
            var pillBg = UiTokens.Mix(Parent?.BackColor ?? _palette.Surface, UiTokens.Warning, _warningBadgeHovered ? .17f : .09f);
            UiPaint.Pill(g, _warningBadgeBounds, badgeText, captionFont, UiTokens.Warning, pillBg, s);
            kpiRight = _warningBadgeBounds.Left - 9f * s;
        }
        else if (!previousBadgeBounds.IsEmpty)
        {
            SyncBadgeHoverAfterPaint(previousBadgeBounds);
        }

        var rowY = 2f * s;
        var rowH = _compact ? Math.Max(1f, Height - 4f * s) : 20f * s;
        MonitorStripPaint.DrawKpiItems(g, left, kpiRight, rowY, rowH, kpis, labelFont, valueFont, captionFont, s);
        if (_compact) return;

        DrawSlotBar(g, left, right, s, cleanup, otherOccupied, unmeasured);

        var details = _data.SlotDetails;
        var parallel = new List<MonitorKpiItem>(3) { new("跨项目并行", details?.ParallelProjects ?? "统计中", UiTokens.TextSecondary) };
        if (details?.SavedTime is { Length: > 0 } saved)
            parallel.Add(new("较串行省", saved, UiTokens.Info));
        if (hasUnmeasured)
        {
            var coverage = _data.DispatchedCount > 0
                ? string.Create(CultureInfo.InvariantCulture, $"已拆解 {_data.MeasuredCount:N0}/{_data.DispatchedCount:N0}")
                : null;
            parallel.Add(new("未拆分", RouterTaskPresentation.FormatSlotDuration(unmeasured), UiPalette.Slate400, coverage, UiTokens.Muted));
        }
        MonitorStripPaint.DrawKpiItems(g, left, right, 32f * s, 20f * s, parallel,
            labelFont, valueFont, captionFont, s);
    }

    private void DrawSlotBar(Graphics g, float left, float right, float s, double cleanup, double otherOccupied, double unmeasured)
    {
        var barRect = new RectangleF(left, 25f * s, Math.Max(8f, right - left), 4.5f * s);
        using (var trackBrush = new SolidBrush(UiPalette.Slate800))
            UiPaint.FillRounded(g, trackBrush, barRect, barRect.Height / 2f);

        var occupied = _data.TotalOccupiedSeconds;
        if (occupied <= 0) return;
        var segments = new List<(double Seconds, Color Color)>(4);
        if (_data.TotalEditorActiveSeconds > 0.001) segments.Add((_data.TotalEditorActiveSeconds, UiTokens.Positive));
        if (cleanup > 0.001) segments.Add((cleanup, UiTokens.Warning));
        if (otherOccupied > 0.001) segments.Add((otherOccupied, UiPalette.Indigo300));
        if (unmeasured > 0.05) segments.Add((unmeasured, UiPalette.Slate500));
        if (segments.Count == 0) return;

        var gap = 1.5f * s;
        var usableBarW = Math.Max(4f, barRect.Width - gap * (segments.Count - 1));
        var minSegW = 3f * s;
        var segTotal = Math.Max(occupied, segments.Sum(seg => seg.Seconds));
        var rawWidths = segments.Select(seg => Math.Max(minSegW, (float)(usableBarW * seg.Seconds / segTotal))).ToArray();
        var rawSum = rawWidths.Sum();
        var scaleFactor = rawSum > usableBarW ? usableBarW / rawSum : 1f;

        var state = g.Save();
        try
        {
            using var clip = UiPaint.RoundedPath(barRect, barRect.Height / 2f);
            g.SetClip(clip, CombineMode.Intersect);
            var x = barRect.X;
            var fullCoverage = segments.Sum(seg => seg.Seconds) >= occupied - 0.06;
            for (var i = 0; i < segments.Count; i++)
            {
                var w = rawWidths[i] * scaleFactor;
                if (w <= 0) continue;
                var drawW = Math.Min(w, barRect.Right - x);
                if (i == segments.Count - 1 && fullCoverage && barRect.Right - (x + drawW) <= 0.5f)
                    drawW = barRect.Right - x;
                if (drawW <= 0) break;
                using var brush = new SolidBrush(segments[i].Color);
                g.FillRectangle(brush, x, barRect.Y, drawW, barRect.Height);
                x += w + gap;
                if (x >= barRect.Right) break;
            }
        }
        finally
        {
            g.Restore(state);
        }
    }

    private void DrawCompactStripRow(
        Graphics g,
        float left,
        float right,
        IReadOnlyList<MonitorKpiItem> items,
        string hintText,
        Font labelFont,
        Font valueFont,
        Font captionFont,
        float s)
    {
        var hintW = MonitorStripPaint.MeasureWidth(g, hintText, captionFont);
        var contentEnd = MonitorStripPaint.DrawKpiItems(g, left, right, 2f * s, Height - 4f * s, items, labelFont, valueFont, captionFont, s);
        if (right - contentEnd >= hintW + 14f * s)
        {
            TextRenderer.DrawText(g, hintText, captionFont,
                new Rectangle((int)Math.Round(right - hintW), 0, hintW, Height), UiTokens.Muted,
                MonitorStripPaint.MeasureFlags | TextFormatFlags.VerticalCenter | TextFormatFlags.Right);
        }
    }
}

/// <summary>Compact owner-drawn KPI summary strip for the Intake service status card.</summary>
internal sealed class IntakeOverviewStrip : Control
{
    private IntakeOverviewMetrics _metrics = new(false, 0, 0, 0, 0, 0, false, 0, "", true);
    private RouterVisualPalette _palette = new(UiTokens.CardSurface);

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal IntakeOverviewMetrics Metrics => _metrics;

    internal IntakeOverviewStrip()
    {
        AccessibleName = "分拣概览";
        Margin = Padding.Empty;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }

    internal void Update(IntakeOverviewMetrics metrics, string summaryText, string? accessibleDescription = null)
    {
        _metrics = metrics;
        Text = summaryText;
        AccessibleDescription = accessibleDescription ?? summaryText;
        Invalidate();
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        BackColor = Parent?.BackColor ?? palette.Surface;
        Invalidate();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        var s = RouterVisualGeometry.Scale(this);
        MonitorStripPaint.DrawInsetCard(g, this, _palette, s);
        if (Width <= 24 || Height <= 10) return;

        var padX = 10f * s;
        using var labelFont = new Font(Font.FontFamily, 10f * s, FontStyle.Regular, GraphicsUnit.Pixel);
        using var valueFont = new Font(Font.FontFamily, 10.5f * s, FontStyle.Bold, GraphicsUnit.Pixel);

        if (!_metrics.CountsKnown)
        {
            TextRenderer.DrawText(g, _metrics.FallbackMessage, labelFont,
                new Rectangle((int)Math.Round(padX), 0, Math.Max(1, Width - (int)Math.Round(padX * 2)), Height),
                UiTokens.Muted,
                MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
            return;
        }

        string T(string zh, string en) => _metrics.Chinese ? zh : en;
        var items = new List<MonitorKpiItem>(6)
        {
            new(T("在途", "In flight"), string.Create(CultureInfo.InvariantCulture, $"{_metrics.InFlight:N0}"),
                _metrics.InFlight > 0 ? UiTokens.Info : UiTokens.Muted),
            new(_metrics.Unconfirmed > 0 ? T("已知待核", "Known review") : T("待核对", "Needs review"),
                string.Create(CultureInfo.InvariantCulture, $"{_metrics.PendingReview:N0}"),
                _metrics.PendingReview > 0 ? UiTokens.Warning : UiTokens.Muted),
        };
        if (_metrics.Unconfirmed > 0)
        {
            items.Add(new(T("待确认", "Unconfirmed"), string.Create(CultureInfo.InvariantCulture, $"{_metrics.Unconfirmed:N0}"), UiTokens.Warning));
        }
        items.Add(new(T("归档保护", "Archive protected"), string.Create(CultureInfo.InvariantCulture, $"{_metrics.ProtectedArchive:N0}"),
            _metrics.ProtectedArchive > 0 ? UiTokens.Accent : UiTokens.Muted));
        if (_metrics.HasTimedHistory)
        {
            items.Add(new(T("今日记录", "Today"), string.Create(CultureInfo.InvariantCulture, $"{_metrics.TodayHistory:N0}"),
                _metrics.TodayHistory > 0 ? UiTokens.TextStrong : UiTokens.Muted));
        }
        if (_metrics.ClosedHistory > 0)
        {
            items.Add(new(T("已结案", "Closed"), string.Create(CultureInfo.InvariantCulture, $"{_metrics.ClosedHistory:N0}"), UiTokens.Positive));
        }

        MonitorStripPaint.DrawKpiItems(g, padX, Width - padX, 0f, Height, items, labelFont, valueFont, labelFont, s);
    }
}
