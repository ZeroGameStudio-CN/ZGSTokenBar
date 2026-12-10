using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class SystemUsagePopoverForm
{
    internal static (long TotalTokens, double? CompositeCacheHitPercent) ComputePeriodSummary(
        IReadOnlyList<ProviderTokenShare> shares,
        string? selectedProviderId)
    {
        if (selectedProviderId is not null)
        {
            var single = shares.FirstOrDefault(s => string.Equals(s.ProviderId, selectedProviderId, StringComparison.Ordinal));
            return (Math.Max(0L, single?.Tokens ?? 0L), single?.CacheHitPercent);
        }

        long totalTokens = 0;
        long totalInput = 0;
        long totalCacheRead = 0;
        double weightedHitSum = 0;
        double weightedTokenSum = 0;
        foreach (var share in shares)
        {
            var tokens = Math.Max(0L, share.Tokens);
            totalTokens = long.MaxValue - totalTokens < tokens ? long.MaxValue : totalTokens + tokens;
            if (share.InputTokens is > 0 and var input
                && share.CacheReadTokens is >= 0 and var read
                && read <= input)
            {
                totalInput = long.MaxValue - totalInput < input ? long.MaxValue : totalInput + input;
                totalCacheRead = long.MaxValue - totalCacheRead < read ? long.MaxValue : totalCacheRead + read;
            }
            if (share.CacheHitPercent is { } hit && tokens > 0)
            {
                weightedHitSum += hit * tokens;
                weightedTokenSum += tokens;
            }
        }

        double? compositeHit = totalInput > 0
            ? Math.Clamp(totalCacheRead * 100d / totalInput, 0d, 100d)
            : weightedTokenSum > 0
                ? Math.Clamp(weightedHitSum / weightedTokenSum, 0d, 100d)
                : null;
        return (totalTokens, compositeHit);
    }

    private void DrawBreakdownSummaryRow(
        Graphics graphics,
        ProviderTokenBreakdown breakdown,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var zh = _text.IsChinese;
        var shares = breakdown.For(_breakdownPeriod);
        var (totalTokens, compositeHit) = ComputePeriodSummary(shares, _selectedProviderId);
        var totalText = totalTokens > 0 ? NativeText.FormatTokenCount(totalTokens) : "—";
        _breakdownSummaryTotalForAcceptance = totalText;
        _breakdownSummaryCacheHitForAcceptance = compositeHit;

        var periodCaption = _selectedProviderId is not null
            ? _breakdownPeriod switch
            {
                TokenBreakdownPeriod.Today => zh ? "本日" : "Today",
                TokenBreakdownPeriod.Week => zh ? "本周" : "Week",
                TokenBreakdownPeriod.ThirtyDays => zh ? "30天" : "30d",
                _ => zh ? "总量" : "All-time",
            }
            : _breakdownPeriod switch
            {
                TokenBreakdownPeriod.Today => zh ? "本日合计" : "Today",
                TokenBreakdownPeriod.Week => zh ? "本周合计" : "Week",
                TokenBreakdownPeriod.ThirtyDays => zh ? "30天合计" : "30d",
                _ => zh ? "总量合计" : "All-time",
            };

        var row = _breakdownSummaryBounds;
        var captionW = (float)Math.Ceiling(graphics.MeasureString(periodCaption, _subtitleFont).Width) + 2f;
        UiPaint.Text(graphics, periodCaption, _subtitleFont, muted,
            new RectangleF(row.X, row.Y, captionW, row.Height), StringAlignment.Near);
        UiPaint.Text(graphics, totalText, _metricValueFont, totalTokens > 0 ? hero : dim,
            new RectangleF(row.X + captionW + 5f, row.Y - 0.5f, Math.Max(32f, 132f - captionW), row.Height), StringAlignment.Near);

        var cacheCaption = _selectedProviderId is not null
            ? (zh ? "缓存" : "Cache")
            : (zh ? "综合缓存" : "Cache");
        var pillW = 64f;
        var pillRect = new RectangleF(row.Right - pillW, row.Y + (row.Height - 15f) / 2f, pillW, 15f);
        var cacheCaptionW = (float)Math.Ceiling(graphics.MeasureString(cacheCaption, _subtitleFont).Width) + 2f;
        UiPaint.Text(graphics, cacheCaption, _subtitleFont, dim,
            new RectangleF(pillRect.X - 5f - cacheCaptionW, row.Y, cacheCaptionW, row.Height), StringAlignment.Far);

        if (compositeHit is { } hit)
        {
            var cacheText = NativeText.FormatCacheHitPercent(hit);
            var cacheColor = CacheHitColor(hit);
            var sm = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var cachePath = RoundedRectangle(pillRect, 4.5f))
            using (var cacheFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, cacheColor, 0.15f)))
            using (var cacheBorder = new Pen(Color.FromArgb(78, cacheColor), 1f))
            {
                graphics.FillPath(cacheFill, cachePath);
                graphics.DrawPath(cacheBorder, cachePath);
            }
            UiIcons.Cache(graphics, new RectangleF(pillRect.X + 5f, pillRect.Y + 3f, 9f, 9f), cacheColor);
            using (var cacheBrush = new SolidBrush(cacheColor))
            {
                UiPaint.Text(graphics, cacheText, _tableValueFont, cacheBrush,
                    new RectangleF(pillRect.X + 15f, pillRect.Y, pillRect.Width - 19f, pillRect.Height), StringAlignment.Far);
            }
            graphics.SmoothingMode = sm;
        }
        else
        {
            UiPaint.Text(graphics, "—", _subtitleFont, dim, pillRect, StringAlignment.Center);
        }
    }

    private static (long Tokens, long Input, long CacheRead, long CacheWrite, double? HitPercent) AggregatePeriodCache(
        IReadOnlyList<ProviderTokenShare> shares,
        string? providerId)
    {
        if (providerId is not null)
        {
            var single = shares.FirstOrDefault(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal));
            return (
                Math.Max(0L, single?.Tokens ?? 0L),
                Math.Max(0L, single?.InputTokens ?? 0L),
                Math.Max(0L, single?.CacheReadTokens ?? 0L),
                Math.Max(0L, single?.CacheWriteTokens ?? 0L),
                single?.CacheHitPercent);
        }

        var (totalTokens, compositeHit) = ComputePeriodSummary(shares, null);
        long input = 0, read = 0, write = 0;
        foreach (var item in shares)
        {
            if (item.InputTokens is > 0 and var inp)
            {
                input = long.MaxValue - input < inp ? long.MaxValue : input + inp;
                var r = Math.Min(inp, Math.Max(0L, item.CacheReadTokens ?? 0L));
                var w = Math.Min(Math.Max(0L, item.CacheWriteTokens ?? 0L), Math.Max(0L, inp - r));
                read = long.MaxValue - read < r ? long.MaxValue : read + r;
                write = long.MaxValue - write < w ? long.MaxValue : write + w;
            }
        }
        return (totalTokens, input, read, write, compositeHit);
    }

    private void DrawPeriodCacheDetail(
        Graphics graphics,
        ProviderTokenBreakdown breakdown,
        string? providerId,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var zh = _text.IsChinese;
        var shares = breakdown.For(_breakdownPeriod);
        var single = providerId is not null
            ? shares.FirstOrDefault(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal))
            : null;
        var accent = providerId is not null ? ProviderAccent(providerId) : RecordedAccent;
        var periodTotal = 0L;
        foreach (var item in shares)
        {
            var add = Math.Max(0L, item.Tokens);
            periodTotal = long.MaxValue - periodTotal < add ? long.MaxValue : periodTotal + add;
        }

        using var trackBrush = new SolidBrush(GraphiteRail);
        graphics.FillRoundedRectangle(trackBrush, _breakdownBarBounds, 2.5f);
        RebuildBreakdownHitTargets();

        var (tokens, input, read, write, hitPercent) = AggregatePeriodCache(shares, providerId);
        var uncached = input > 0 ? Math.Max(0L, input - read - write) : 0L;
        var writeColor = ReceiveAccent;
        var missColor = Color.FromArgb(88, 96, 112);

        var row1Y = _breakdownBarBounds.Bottom + 7f;
        var row2Y = _breakdownBarBounds.Bottom + 27f;
        var x = _breakdownBarBounds.X;
        var w = _breakdownBarBounds.Width;

        // Bar: All-scope segments by provider share (mirroring the top speed bar); single-agent segments by cache composition.
        if (providerId is null)
        {
            var providerSegs = LayoutBreakdownBar(_breakdownBarBounds, shares);
            _allScopeBarSegmentCount = providerSegs.Count;
            if (providerSegs.Count > 0)
            {
                var state = graphics.Save();
                var smoothing = graphics.SmoothingMode;
                graphics.SmoothingMode = SmoothingMode.AntiAlias;
                using (var clipPath = RoundedRectangle(_breakdownBarBounds, 2.5f))
                    graphics.SetClip(clipPath);
                foreach (var (share, rect) in providerSegs)
                {
                    using var segBrush = new SolidBrush(ProviderAccent(share.ProviderId));
                    graphics.FillRectangle(segBrush, rect);
                }
                graphics.SmoothingMode = smoothing;
                graphics.Restore(state);
            }
        }
        else
        {
            _allScopeBarSegmentCount = 0;
            if (input > 0)
            {
                var segs = new List<(long Value, Color Color)>(3);
                if (read > 0) segs.Add((read, accent));
                if (write > 0) segs.Add((write, writeColor));
                if (uncached > 0) segs.Add((uncached, missColor));

                var laidOut = LayoutProportionalBar(_breakdownBarBounds, segs);
                if (laidOut.Count > 0)
                {
                    var state = graphics.Save();
                    var smoothing = graphics.SmoothingMode;
                    graphics.SmoothingMode = SmoothingMode.AntiAlias;
                    using (var clipPath = RoundedRectangle(_breakdownBarBounds, 2.5f))
                        graphics.SetClip(clipPath);
                    foreach (var (segColor, segRect) in laidOut)
                    {
                        using var segBrush = new SolidBrush(segColor);
                        graphics.FillRectangle(segBrush, segRect);
                    }
                    graphics.SmoothingMode = smoothing;
                    graphics.Restore(state);
                }
            }
        }

        // Row 1: Cache read / write / uncached figures. Omit colored dots in All-scope so they never clash with provider colors on the bar.
        if (input > 0)
        {
            var showCacheDots = providerId is not null;
            void DrawCacheMetric(float mx, float mw, Color dotColor, string label, string value, StringAlignment align = StringAlignment.Near)
            {
                var labelW = (float)Math.Ceiling(graphics.MeasureString(label, _subtitleFont).Width);
                var valW = (float)Math.Ceiling(graphics.MeasureString(value, _tableValueFont).Width);
                var dotLead = showCacheDots ? 7.5f : 0f;
                var totalW = dotLead + labelW + 4f + valW;
                var drawX = align == StringAlignment.Far
                    ? Math.Max(mx, mx + mw - totalW)
                    : align == StringAlignment.Center
                        ? mx + Math.Max(0f, (mw - totalW) / 2f)
                        : mx;
                if (showCacheDots)
                {
                    var sm = graphics.SmoothingMode;
                    graphics.SmoothingMode = SmoothingMode.AntiAlias;
                    using (var dotBrush = new SolidBrush(dotColor))
                        graphics.FillEllipse(dotBrush, drawX, row1Y + 5f, 4.5f, 4.5f);
                    graphics.SmoothingMode = sm;
                }
                UiPaint.Text(graphics, label, _subtitleFont, muted,
                    new RectangleF(drawX + dotLead, row1Y, labelW + 2f, 15f), StringAlignment.Near);
                UiPaint.Text(graphics, value, _tableValueFont, hero,
                    new RectangleF(drawX + dotLead + labelW + 3f, row1Y, valW + 4f, 15f), StringAlignment.Near);
            }

            if (write > 0)
            {
                DrawCacheMetric(x, 90f, accent, zh ? "缓存读" : "Read", NativeText.FormatTokenCount(read), StringAlignment.Near);
                DrawCacheMetric(x + 92f, 84f, writeColor, zh ? "缓存写" : "Write", NativeText.FormatTokenCount(write), StringAlignment.Center);
                DrawCacheMetric(x + 176f, 84f, missColor, zh ? "未命中" : "Miss", NativeText.FormatTokenCount(uncached), StringAlignment.Far);
            }
            else
            {
                var hitText = hitPercent is { } h ? $" ({NativeText.FormatCacheHitPercent(h)})" : string.Empty;
                var missPct = Math.Clamp(uncached * 100d / input, 0d, 100d);
                DrawCacheMetric(x, 146f, accent, zh ? "缓存读" : "Cache read", NativeText.FormatTokenCount(read) + hitText, StringAlignment.Near);
                DrawCacheMetric(x + 148f, 112f, missColor, zh ? "未命中" : "Uncached",
                    $"{NativeText.FormatTokenCount(uncached)} ({missPct.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)}%)", StringAlignment.Far);
            }
        }
        else if (tokens > 0)
        {
            var summary = zh
                ? $"本周期共 {NativeText.FormatTokenCount(tokens)} · 暂无缓存细分记录"
                : $"{NativeText.FormatTokenCount(tokens)} in period · no cache split";
            UiPaint.Text(graphics, summary, _subtitleFont, dim, new RectangleF(x, row1Y, w, 15f), StringAlignment.Near);
        }
        else
        {
            var empty = providerId is not null
                ? (zh ? $"本周期暂无 {ProviderDisplayName(providerId)} 用量" : $"No {ProviderDisplayName(providerId)} usage in this period")
                : (zh ? "该周期暂无用量" : "No usage in this period");
            UiPaint.Text(graphics, empty, _subtitleFont, dim, new RectangleF(x, row1Y, w, 15f), StringAlignment.Near);
        }

        // Row 2: Unified footer line (single-agent share + Back-to-All, or All-scope colored provider legend matching the segmented bar).
        if (providerId is not null)
        {
            var backLabel = zh ? "切回全部 ›" : "All tools ›";
            var backW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(backLabel, _subtitleFont).Width) + 8f, 46f, 70f);
            _backToAllBounds = new RectangleF(_breakdownBarBounds.Right - backW, row2Y, backW, 15f);
            var backHover = _hoverLogicalPoint is { } bpt && _backToAllBounds.Contains(bpt);

            string contextText;
            if (single is { Tokens: > 0 } && periodTotal > 0)
            {
                var periodLabel = _breakdownPeriod switch
                {
                    TokenBreakdownPeriod.Today => zh ? "本日" : "today",
                    TokenBreakdownPeriod.Week => zh ? "本周" : "week",
                    TokenBreakdownPeriod.ThirtyDays => zh ? "30天" : "30d",
                    _ => zh ? "总计" : "all-time",
                };
                var pct = FormatSharePercent(single.SharePercent, shares.Count);
                contextText = zh
                    ? $"占全部{periodLabel} {pct} ({NativeText.FormatTokenCount(single.Tokens)}/{NativeText.FormatTokenCount(periodTotal)})"
                    : $"{pct} of {periodLabel} ({NativeText.FormatTokenCount(single.Tokens)}/{NativeText.FormatTokenCount(periodTotal)})";
            }
            else
            {
                contextText = zh ? "仅展示当前 Agent 统计" : "Scoped strictly to selected agent";
            }
            UiPaint.Text(graphics, contextText, _subtitleFont, dim,
                new RectangleF(x, row2Y, Math.Max(40f, w - backW - 6f), 15f), StringAlignment.Near);
            using var backBrush = new SolidBrush(backHover ? GraphiteHeroText : accent);
            UiPaint.Text(graphics, backLabel, _subtitleFont, backBrush, _backToAllBounds, StringAlignment.Far);
            return;
        }

        _backToAllBounds = RectangleF.Empty;
        var activeShares = shares.Where(s => s.Tokens > 0).Take(4).ToArray();
        if (activeShares.Length == 0)
        {
            UiPaint.Text(graphics, zh ? "全部 Agent 汇总" : "All agents combined", _subtitleFont, dim,
                new RectangleF(x, row2Y, w, 15f), StringAlignment.Near);
            return;
        }

        var compactPct = activeShares.Length >= 3;
        var legendX = x;
        var maxLegendRight = _breakdownBarBounds.Right;
        var smLegend = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        for (var i = 0; i < activeShares.Length; i++)
        {
            var share = activeShares[i];
            var pctLabel = compactPct
                ? FormatCompactSharePercent(share.SharePercent, activeShares.Length)
                : FormatSharePercent(share.SharePercent, activeShares.Length);
            var itemText = $"{share.DisplayName} {pctLabel}";
            var textW = (float)Math.Ceiling(graphics.MeasureString(itemText, _subtitleFont).Width) + 1f;
            const float dotSize = 4.5f;
            const float dotGap = 3f;
            var itemW = dotSize + dotGap + textW;
            if (i > 0 && legendX + itemW > maxLegendRight) break;
            var availTextW = Math.Max(12f, Math.Min(textW, maxLegendRight - (legendX + dotSize + dotGap)));
            using (var dotBrush = new SolidBrush(ProviderAccent(share.ProviderId)))
                graphics.FillEllipse(dotBrush, legendX, row2Y + 5f, dotSize, dotSize);
            UiPaint.Text(graphics, itemText, _subtitleFont, muted,
                new RectangleF(legendX + dotSize + dotGap, row2Y, availTextW, 15f), StringAlignment.Near);
            legendX += dotSize + dotGap + availTextW + (compactPct ? 6f : 9f);
        }
        graphics.SmoothingMode = smLegend;

        if (_scopePillTargets.Count >= 3)
        {
            var dragHint = zh ? "顶部可拖动排序" : "Drag tabs";
            var hintW = (float)Math.Ceiling(graphics.MeasureString(dragHint, _subtitleFont).Width) + 2f;
            if (legendX + 4f + hintW <= _breakdownBarBounds.Right)
            {
                UiPaint.Text(graphics, dragHint, _subtitleFont, dim,
                    new RectangleF(_breakdownBarBounds.Right - hintW, row2Y, hintW, 15f), StringAlignment.Far);
            }
        }
    }

    internal static IReadOnlyList<(Color Color, RectangleF Rect)> LayoutProportionalBar(
        RectangleF barBounds,
        IReadOnlyList<(long Value, Color Color)> segments)
    {
        if (segments.Count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];
        double total = 0;
        for (var i = 0; i < segments.Count; i++)
            total += Math.Max(0d, segments[i].Value);
        if (total <= 0) return [];

        var count = segments.Count;
        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(3f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, segments[i].Value) / total));
            if (raw < minWidth)
            {
                deficit += minWidth - raw;
                widths[i] = minWidth;
            }
            else
            {
                spareCapacity += raw - minWidth;
                widths[i] = raw;
            }
        }
        if (deficit > 0 && spareCapacity > 0)
        {
            for (var i = 0; i < count; i++)
            {
                if (widths[i] <= minWidth) continue;
                var spare = widths[i] - minWidth;
                widths[i] -= deficit * (spare / spareCapacity);
            }
        }

        var result = new (Color, RectangleF)[count];
        var x = barBounds.X;
        for (var i = 0; i < count; i++)
        {
            var width = i == count - 1
                ? Math.Max(1f, barBounds.Right - x)
                : Math.Max(1f, widths[i]);
            result[i] = (segments[i].Color, new RectangleF(x, barBounds.Y, width, barBounds.Height));
            x += width + gap;
        }
        return result;
    }

    internal static string FormatCompactSharePercent(double sharePercent, int providerCount)
    {
        if (sharePercent <= 0) return "0%";
        if (sharePercent < 0.5) return "<1%";
        if (sharePercent >= 99.5 && providerCount > 1) return ">99%";
        if (sharePercent >= 99.5) return "100%";
        return $"{Math.Round(sharePercent, MidpointRounding.AwayFromZero).ToString("0", System.Globalization.CultureInfo.InvariantCulture)}%";
    }

    private static Color CacheHitColor(double hitPercent) => hitPercent switch
    {
        >= 95 => RecordedAccent,
        >= 88 => ReceiveAccent,
        _ => EstimateAccent,
    };

    private void RebuildBreakdownHitTargets()
    {
        // Summary total, cache hit %, and read/write/uncached figures are already shown inline around the bar;
        // omit hover tooltips here so nothing pops up to cover the summary row.
        _breakdownHitTargets.Clear();
        _hoverBreakdownLabel = null;
        _hoverBreakdownTargetBounds = RectangleF.Empty;
    }

    internal static IReadOnlyList<(ProviderTokenShare Share, RectangleF Rect)> LayoutBreakdownBar(
        RectangleF barBounds,
        IReadOnlyList<ProviderTokenShare> shares)
    {
        var count = Math.Min(4, shares.Count);
        if (count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];

        double total = 0;
        for (var i = 0; i < count; i++)
            total += Math.Max(0d, shares[i].Tokens);
        if (total <= 0) return [];

        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(5f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, shares[i].Tokens) / total));
            if (raw < minWidth)
            {
                deficit += minWidth - raw;
                widths[i] = minWidth;
            }
            else
            {
                spareCapacity += raw - minWidth;
                widths[i] = raw;
            }
        }

        if (deficit > 0 && spareCapacity > 0)
        {
            for (var i = 0; i < count; i++)
            {
                if (widths[i] <= minWidth) continue;
                var spare = widths[i] - minWidth;
                widths[i] -= deficit * (spare / spareCapacity);
            }
        }

        var result = new (ProviderTokenShare, RectangleF)[count];
        var x = barBounds.X;
        for (var i = 0; i < count; i++)
        {
            var width = i == count - 1
                ? Math.Max(1f, barBounds.Right - x)
                : Math.Max(1f, widths[i]);
            result[i] = (shares[i], new RectangleF(x, barBounds.Y, width, barBounds.Height));
            x += width + gap;
        }
        return result;
    }

    internal static string FormatSharePercent(double sharePercent, int providerCount)
    {
        if (sharePercent <= 0) return "0%";
        if (sharePercent < 0.1) return "<0.1%";
        if (sharePercent >= 99.95 && providerCount > 1) return ">99.9%";
        if (sharePercent >= 99.95) return "100%";
        return $"{sharePercent.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)}%";
    }

    private static Color ProviderAccent(string providerId) => providerId switch
    {
        ExternalProviderTokenLedger.CodexProviderId => Color.FromArgb(56, 201, 150),
        ExternalProviderTokenLedger.AntigravityProviderId => Color.FromArgb(91, 156, 246),
        ExternalProviderTokenLedger.GrokProviderId => Color.FromArgb(76, 201, 224),
        ExternalProviderTokenLedger.ClaudeProviderId => Color.FromArgb(229, 162, 60),
        _ => Color.FromArgb(142, 159, 245),
    };

    private void DrawHeatmapHoverOverlay(Graphics graphics, RectangleF body, string tip, RectangleF target, Color? accent = null)
    {
        var split = tip.IndexOf(" · ", StringComparison.Ordinal);
        var dateText = split >= 0 ? tip[..split] : tip;
        var valueText = split >= 0 ? tip[(split + 3)..] : string.Empty;

        var dateWidth = (float)Math.Ceiling(graphics.MeasureString(dateText, _detailFont).Width);
        var valueWidth = valueText.Length > 0 ? (float)Math.Ceiling(graphics.MeasureString(valueText, _tableValueFont).Width) : 0f;
        const float height = 22f;
        var dateSlot = dateWidth + 2f;
        var valueSlot = valueWidth > 0 ? valueWidth + 4f : 0f;
        var desiredWidth = 16f + dateSlot + (valueSlot > 0 ? 4f + valueSlot : 0f) + 7f;

        var inLeftColumn = target.X < body.X + 300f;
        var minX = inLeftColumn ? body.X + 14f : body.X + 304f;
        var maxRight = inLeftColumn ? Math.Min(body.Right - 14f, body.X + 286f) : body.Right - 14f;
        var maxPillWidth = Math.Max(80f, maxRight - minX);
        var clipped = desiredWidth > maxPillWidth;
        var width = clipped ? maxPillWidth : desiredWidth;

        var centerX = target.X + target.Width / 2f;
        var maxX = Math.Max(minX, maxRight - width);
        var x = Math.Clamp(centerX - width / 2f, minX, maxX);

        const float gap = 5f;
        var placeAbove = target.Y >= body.Y + 180f && target.Y - height - gap >= body.Y + 180f;
        var y = placeAbove ? target.Y - height - gap : target.Bottom + gap;
        var pill = new RectangleF(x, y, width, height);
        _lastHoverTooltipBounds = pill;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(pill.X, pill.Y + 2f, pill.Width, pill.Height), 6f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(110, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        var tipAccent = accent ?? RecordedAccent;
        using var bgBrush = new SolidBrush(Color.FromArgb(248, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(145, tipAccent), 1f);
        using (var pillPath = RoundedRectangle(pill, 6f))
        {
            graphics.FillPath(bgBrush, pillPath);
            graphics.DrawPath(borderPen, pillPath);
        }

        var tipX = Math.Clamp(centerX, pill.X + 7f, pill.Right - 7f);
        if (placeAbove)
        {
            PointF[] fillTri = [new(tipX - 4f, pill.Bottom - 0.6f), new(tipX + 4f, pill.Bottom - 0.6f), new(tipX, pill.Bottom + 3.6f)];
            graphics.FillPolygon(bgBrush, fillTri);
            graphics.DrawLine(borderPen, tipX - 4f, pill.Bottom, tipX, pill.Bottom + 3.6f);
            graphics.DrawLine(borderPen, tipX, pill.Bottom + 3.6f, tipX + 4f, pill.Bottom);
        }
        else
        {
            PointF[] fillTri = [new(tipX - 4f, pill.Top + 0.6f), new(tipX + 4f, pill.Top + 0.6f), new(tipX, pill.Top - 3.6f)];
            graphics.FillPolygon(bgBrush, fillTri);
            graphics.DrawLine(borderPen, tipX - 4f, pill.Top, tipX, pill.Top - 3.6f);
            graphics.DrawLine(borderPen, tipX, pill.Top - 3.6f, tipX + 4f, pill.Top);
        }

        using var dotBrush = new SolidBrush(tipAccent);
        graphics.FillEllipse(dotBrush, pill.X + 8f, pill.Y + (pill.Height - 4f) / 2f, 4f, 4f);
        using var dateBrush = new SolidBrush(GraphitePrimaryText);
        var innerWidth = Math.Max(20f, pill.Width - 23f);
        if (valueText.Length == 0)
        {
            UiPaint.Text(graphics, dateText, _detailFont, dateBrush,
                new RectangleF(pill.X + 16f, pill.Y + 3.5f, innerWidth, 15f), StringAlignment.Near, ellipsis: clipped);
        }
        else
        {
            var dateBoxW = clipped ? Math.Min(dateSlot, Math.Max(36f, innerWidth * 0.45f)) : dateSlot;
            var valueBoxW = clipped ? Math.Max(16f, innerWidth - dateBoxW - 4f) : valueSlot;
            UiPaint.Text(graphics, dateText, _detailFont, dateBrush,
                new RectangleF(pill.X + 16f, pill.Y + 3.5f, dateBoxW, 15f), StringAlignment.Near, ellipsis: clipped);
            UiPaint.Text(graphics, valueText, _tableValueFont, dotBrush,
                new RectangleF(pill.X + 16f + dateBoxW + 4f, pill.Y + 3.5f, valueBoxW, 15f), StringAlignment.Near, ellipsis: clipped);
        }
        graphics.SmoothingMode = smoothing;
    }

    /// <summary>"Since" stamp of the totals: month/day and time, with the year only when it differs.</summary>
    internal static string TotalsSince(DateTimeOffset since, DateTimeOffset now)
    {
        var local = since.ToLocalTime();
        return local.ToString(local.Year == now.ToLocalTime().Year ? "M/d HH:mm" : "yyyy/M/d HH:mm", System.Globalization.CultureInfo.InvariantCulture);
    }

    /// <summary>Area curve of hourly tokens: shared accent, faint baseline, the current hour marked.</summary>
    internal static void DrawHourlyCurve(Graphics graphics, RectangleF bounds, IReadOnlyList<long>? hourly)
    {
        using (var baseline = new Pen(UiPalette.Slate500.WithAlpha(60), 1))
            graphics.DrawLine(baseline, bounds.Left, bounds.Bottom - .5f, bounds.Right, bounds.Bottom - .5f);
        if (hourly is not { Count: > 1 }) return;
        var peak = Math.Max(1, hourly.Max());
        var step = bounds.Width / (hourly.Count - 1);
        var points = hourly.Select((value, index) => new PointF(
            bounds.Left + index * step,
            bounds.Bottom - 1 - (float)(value / (double)peak) * (bounds.Height - 3))).ToArray();
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
        using (var area = new System.Drawing.Drawing2D.GraphicsPath())
        {
            area.AddLine(bounds.Left, bounds.Bottom, points[0].X, points[0].Y);
            area.AddCurve(points, .35f);
            area.AddLine(points[^1].X, points[^1].Y, bounds.Right, bounds.Bottom);
            area.CloseFigure();
            using var fill = new System.Drawing.Drawing2D.LinearGradientBrush(bounds, UiTokens.Accent.WithAlpha(90), UiTokens.Accent.WithAlpha(8),
                System.Drawing.Drawing2D.LinearGradientMode.Vertical);
            graphics.FillPath(fill, area);
        }
        using (var line = new Pen(UiTokens.Accent, 1.5f) { LineJoin = System.Drawing.Drawing2D.LineJoin.Round })
            graphics.DrawCurve(line, points, .35f);
        using (var dot = new SolidBrush(UiTokens.TextStrong))
            graphics.FillEllipse(dot, points[^1].X - 2.5f, points[^1].Y - 2.5f, 5, 5);
        graphics.SmoothingMode = smoothing;
    }
}
