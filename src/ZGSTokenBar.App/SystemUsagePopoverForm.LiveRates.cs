using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class SystemUsagePopoverForm
{
    private void DrawLiveRates(
        Graphics graphics,
        RectangleF body,
        SystemUsageSnapshot snapshot,
        Brush primary,
        Brush muted)
    {
        var zh = _text.IsChinese;
        var live = snapshot.CurrentLiveRate;
        using var hero = new SolidBrush(GraphiteHeroText);
        using var dim = new SolidBrush(GraphiteMutedText);
        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var receive = new SolidBrush(ReceiveAccent);
        using var send = new SolidBrush(SendAccent);
        using var cardBorder = new Pen(GraphiteCardBorder, 1f);
        using var innerDivider = new Pen(GraphiteDivider, 1f);
        var dy = 0f;
        RectangleF At(float x, float y, float width, float height) => new(body.X + x, body.Y + y + dy, width, height);
        void TextAt(string value, Font font, Brush brush, float x, float y, float width, float height,
            StringAlignment align = StringAlignment.Near) => UiPaint.Text(graphics, value, font, brush, At(x, y, width, height), align);
        const float leftWidth = 300f;
        const float rightX = 300f;
        var rightWidth = Math.Max(120f, body.Width - rightX - 12f);
        void Panel(float y, float height)
        {
            var rect = At(12, y, leftWidth - 24, height);
            using var path = RoundedRectangle(rect, 8.5f);
            using var fill = new SolidBrush(GraphiteCardSurface);
            graphics.FillPath(fill, path);
            graphics.DrawPath(cardBorder, path);
        }

        var scopedStatus = SelectedProviderLiveStatus(live);
        var rateTitle = _selectedProviderId is { } scopedId
            ? (zh ? $"{ProviderDisplayName(scopedId)} 响应均速" : $"{ProviderDisplayName(scopedId)} avg rate")
            : _metrics[0].Label;
        var rateNumber = _selectedProviderId is not null
            ? (scopedStatus is { Measured: > 0 } ? $"{scopedStatus.Measured:0.0}"
                : scopedStatus?.RecordedAt is not null ? "0.0" : "—")
            : (snapshot.CurrentOutputRate is { } totalRate ? $"{totalRate:0.0}" : "—");
        var latestValue = _selectedProviderId is not null
            ? (scopedStatus?.RecordedAt?.ToLocalTime().ToString("HH:mm:ss") ?? "—")
            : _metrics[1].Value;
        var estValue = _selectedProviderId is not null
            ? (scopedStatus is { Estimated: > 0 } ? $"≈{scopedStatus.Estimated:0.#} tok/s" : "—")
            : _metrics[2].Value;
        var genText = _selectedProviderId is not null
            ? (live is null ? "—" : (scopedStatus?.Generating ?? 0).ToString())
            : (live?.Generating.ToString() ?? "—");
        var toolsText = _selectedProviderId is not null
            ? (live is null ? "—" : (scopedStatus?.Tools ?? 0).ToString())
            : (live?.Tools.ToString() ?? "—");

        // Card 1: Response average rate (compact 98px height, crisp ivory hero + share pill in single-agent view).
        Panel(40, 98);
        TextAt(rateTitle, _metricLabelFont, muted, 22, 47, 148, 13);
        TextAt(zh ? "近1分钟 · 最近响应" : "Latest · 1 min", _subtitleFont, dim, 174, 47, 104, 13, StringAlignment.Far);
        TextAt(rateNumber, _liveValueFont, hero, 22, 58, 160, 26);
        if (rateNumber != "—")
        {
            var numW = (float)Math.Ceiling(graphics.MeasureString(rateNumber, _liveValueFont).Width);
            TextAt("tok/s", _detailFont, muted, Math.Min(166f, 22f + numW - 2f), 68, 42, 14);
        }
        if (_selectedProviderId is { } shareScopeId)
        {
            var totalMeasured = snapshot.CurrentOutputRate ?? 0d;
            var scopedMeasured = scopedStatus?.Measured ?? 0d;
            var scopeAccentColor = ProviderAccent(shareScopeId);
            string shareChipText;
            if (scopedMeasured > 0 && totalMeasured > 0)
            {
                var sharePct = Math.Clamp(scopedMeasured * 100d / totalMeasured, 0d, 100d);
                var pctText = FormatSharePercent(sharePct, live?.ProviderRates.Count ?? 1);
                shareChipText = zh ? $"占全局 {pctText}" : $"{pctText} of all";
            }
            else
            {
                shareChipText = zh ? "当前空闲" : "Idle";
            }
            var chipW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(shareChipText, _subtitleFont).Width) + 12f, 44f, 88f);
            var chipRect = At(278f - chipW, 63f, chipW, 16f);
            using var chipPath = RoundedRectangle(chipRect, 4.5f);
            using var chipFill = new SolidBrush(scopedMeasured > 0
                ? UiTokens.Mix(GraphiteTileSurface, scopeAccentColor, 0.14f)
                : GraphiteTileSurface);
            using var chipBorder = new Pen(scopedMeasured > 0
                ? Color.FromArgb(95, scopeAccentColor)
                : GraphiteTileBorder, 1f);
            using var chipTextBrush = new SolidBrush(scopedMeasured > 0 ? scopeAccentColor : GraphiteMutedText);
            graphics.FillPath(chipFill, chipPath);
            graphics.DrawPath(chipBorder, chipPath);
            UiPaint.Text(graphics, shareChipText, _subtitleFont, chipTextBrush, chipRect, StringAlignment.Center);
        }

        _rateBarBounds = At(22, _selectedProviderId is not null ? 94f : 88f, 256, 4.5f);
        using (var railBrush = new SolidBrush(GraphiteRail))
            graphics.FillRoundedRectangle(railBrush, _rateBarBounds, 2.25f);
        DrawRateBreakdown(graphics, body, snapshot, primary, muted);
        graphics.DrawLine(innerDivider, body.X + 22f, body.Y + 112f, body.X + 278f, body.Y + 112f);
        TextAt(zh ? "最近响应" : "Latest", _subtitleFont, dim, 22, 117, 46, 14);
        TextAt(latestValue, _tableValueFont, latestValue == "—" ? dim : primary, 68, 117, 66, 14, StringAlignment.Near);
        TextAt(zh ? "生成中估算" : "Est.", _subtitleFont, dim, 142, 117, 56, 14, StringAlignment.Far);
        TextAt(estValue, _tableValueFont, estValue == "—" ? dim : estimated, 200, 117, 78, 14, StringAlignment.Far);

        // Card 2: Concurrency strip (compact 30px height with crisp center hairline).
        Panel(144, 30);
        using (var genDot = new SolidBrush(ProviderAccent(ExternalProviderTokenLedger.CodexProviderId)))
            graphics.FillEllipse(genDot, body.X + 23f, body.Y + 156.5f, 5f, 5f);
        graphics.FillEllipse(send, body.X + 161f, body.Y + 156.5f, 5f, 5f);
        graphics.DrawLine(innerDivider, body.X + 150f, body.Y + 150f, body.X + 150f, body.Y + 168f);
        TextAt(zh ? "生成中" : "Generating", _detailFont, primary, 33, 152, 74, 14);
        TextAt(genText, _metricValueFont, hero, 110, 152, 30, 14, StringAlignment.Far);
        TextAt(zh ? "工具中" : "Tools", _detailFont, primary, 171, 152, 70, 14);
        TextAt(toolsText, _metricValueFont, hero, 246, 152, 32, 14, StringAlignment.Far);

        // Card 3: Token activity heatmap + compact baseline strip + unified-period breakdown.
        var tokenSectionHeight = EffectiveTokenSectionHeight;
        Panel(180, tokenSectionHeight - 6);
        var activity = EffectiveActivityView();
        var grain = _grainOverride ?? activity?.Grain ?? TokenActivityGrain.Daily;
        var effectiveActivity = activity is null ? null : activity with { Grain = grain };
        var scopeAccent = _selectedProviderId is { } activeScopeId ? ProviderAccent(activeScopeId) : (Color?)null;
        _grainToggleBounds = At(182, 185, 96, 18);
        _heatmapBounds = effectiveActivity is null ? RectangleF.Empty : At(18, 206, 264, 72);
        var activityHeading = zh ? "用量活动" : "Token activity";
        var activityHeadingW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(activityHeading, _metricLabelFont).Width) + 2f, 44f, 96f);
        TextAt(activityHeading, _metricLabelFont, primary, 22, 188, activityHeadingW, 13);
        if (_selectedProviderId is { } badgeId)
        {
            var badgeText = ProviderDisplayName(badgeId);
            var badgeW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(badgeText, _subtitleFont).Width) + 10f, 28f, 58f);
            var badgeX = Math.Min(182f - badgeW - 6f, 22f + activityHeadingW + 5f);
            var badgeRect = At(badgeX, 187, badgeW, 14);
            var accent = ProviderAccent(badgeId);
            using var badgePath = RoundedRectangle(badgeRect, 4.5f);
            using var badgeFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, accent, 0.16f));
            using var badgeBorder = new Pen(Color.FromArgb(90, accent), 1f);
            using var badgeTextBrush = new SolidBrush(accent);
            graphics.FillPath(badgeFill, badgePath);
            graphics.DrawPath(badgeBorder, badgePath);
            UiPaint.Text(graphics, badgeText, _subtitleFont, badgeTextBrush, badgeRect, StringAlignment.Center);
        }
        UiPaint.Segmented(graphics, _grainToggleBounds,
            zh ? new[] { "每日", "每周" } : new[] { "Daily", "Weekly" },
            grain == TokenActivityGrain.Weekly ? 1 : 0, _subtitleFont, graphite: true);

        string? hoverTip = null;
        var hoverTarget = RectangleF.Empty;
        var hoverAccent = scopeAccent ?? ProviderAccent(string.Empty);
        _baselineStripBounds = RectangleF.Empty;
        _breakdownSummaryBounds = RectangleF.Empty;
        _breakdownSummaryTotalForAcceptance = null;
        _breakdownSummaryCacheHitForAcceptance = null;
        _lastHoverTooltipBounds = RectangleF.Empty;
        if (effectiveActivity is not null)
        {
            if (_hoverLogicalPoint is { } hoverPt
                && UiPaint.TryHitActivityHeatmap(_heatmapBounds, effectiveActivity, hoverPt, zh, out var computedLabel, out var hitWeek, out var hitDay, out var computedBounds))
            {
                var enriched = EnrichHeatmapTooltip(computedLabel, hitWeek, hitDay, effectiveActivity);
                hoverTip = enriched;
                hoverTarget = computedBounds;
                _hoverHeatmapLabel = enriched;
                _hoverHeatmapTargetBounds = computedBounds;
            }
            else
            {
                _hoverHeatmapLabel = null;
                _hoverHeatmapTargetBounds = RectangleF.Empty;
            }

            UiPaint.ActivityHeatmap(graphics, _heatmapBounds, effectiveActivity, _subtitleFont, zh, _hoverLogicalPoint, scopeAccent);

            // Compact historical baseline strip belonging directly to the 12-week heatmap (Day avg / Week avg).
            _baselineStripBounds = At(20, 281, 260, 19);
            using (var stripPath = RoundedRectangle(_baselineStripBounds, 5.5f))
            using (var stripFill = new SolidBrush(GraphiteTileSurface))
            using (var stripBorder = new Pen(GraphiteTileBorder, 1f))
            {
                graphics.FillPath(stripFill, stripPath);
                graphics.DrawPath(stripBorder, stripPath);
            }
            var midX = _baselineStripBounds.X + _baselineStripBounds.Width / 2f;
            graphics.DrawLine(innerDivider, midX, _baselineStripBounds.Y + 4f, midX, _baselineStripBounds.Bottom - 4f);
            var dayAvgBrush = grain == TokenActivityGrain.Daily ? hero : primary;
            var weekAvgBrush = grain == TokenActivityGrain.Weekly ? hero : primary;
            UiPaint.Text(graphics, zh ? "日均" : "Day avg", _subtitleFont, dim,
                new RectangleF(_baselineStripBounds.X + 8f, _baselineStripBounds.Y, 46f, _baselineStripBounds.Height), StringAlignment.Near);
            UiPaint.Text(graphics, NativeText.FormatTokenCount(effectiveActivity.DayAverage), _tableValueFont, dayAvgBrush,
                new RectangleF(_baselineStripBounds.X + 54f, _baselineStripBounds.Y, 68f, _baselineStripBounds.Height), StringAlignment.Far);
            UiPaint.Text(graphics, zh ? "周均" : "Wk avg", _subtitleFont, dim,
                new RectangleF(midX + 8f, _baselineStripBounds.Y, 46f, _baselineStripBounds.Height), StringAlignment.Near);
            UiPaint.Text(graphics, NativeText.FormatTokenCount(effectiveActivity.WeekAverage), _tableValueFont, weekAvgBrush,
                new RectangleF(midX + 54f, _baselineStripBounds.Y, 68f, _baselineStripBounds.Height), StringAlignment.Far);
        }
        else
        {
            _hoverHeatmapLabel = null;
            _hoverHeatmapTargetBounds = RectangleF.Empty;
            TextAt(zh ? "暂无按日用量" : "No daily totals yet", _detailFont, dim, 24, 240, 252, 14);
        }

        if (HasProviderBreakdown && _content?.ProviderBreakdown is { } breakdown)
        {
            _breakdownPeriodBounds = At(114, 313, 166, 18);
            _breakdownSummaryBounds = At(20, 335, 260, 19);
            _breakdownBarBounds = At(20, 358, 260, 5);
            graphics.DrawLine(innerDivider, body.X + 20, body.Y + 307, body.X + 280, body.Y + 307);
            var subTitle = _selectedProviderId is { } subScopeId
                ? (zh ? $"{ProviderDisplayName(subScopeId)} 汇总" : $"{ProviderDisplayName(subScopeId)} summary")
                : (zh ? "用量汇总" : "Summary");
            TextAt(subTitle, _metricLabelFont, primary, 20, 315, 92, 14);
            UiPaint.Segmented(graphics, _breakdownPeriodBounds,
                zh ? new[] { "本日", "本周", "30天", "总量" } : new[] { "Day", "Wk", "30d", "All" },
                (int)_breakdownPeriod, _subtitleFont, graphite: true);

            DrawBreakdownSummaryRow(graphics, breakdown, hero, primary, muted, dim);
            DrawPeriodCacheDetail(graphics, breakdown, _selectedProviderId, hero, primary, muted, dim);
        }
        else
        {
            _allScopeBarSegmentCount = 0;
            _breakdownPeriodBounds = RectangleF.Empty;
            _breakdownSummaryBounds = RectangleF.Empty;
            _breakdownBarBounds = RectangleF.Empty;
            _backToAllBounds = RectangleF.Empty;
            _breakdownHitTargets.Clear();
            _hoverBreakdownLabel = null;
            _hoverBreakdownTargetBounds = RectangleF.Empty;
        }
        dy = tokenSectionHeight;

        // Card 4: System network (explicit global tag when scoped to a single agent).
        Panel(180, 68);
        var history = snapshot.NetworkHistory;
        var netTitle = _selectedProviderId is not null
            ? (zh ? "本机网络 · 全局" : "System network · All")
            : (zh ? "本机网络" : "System network");
        TextAt(netTitle, _metricLabelFont, primary, 22, 186, 140, 13);
        TextAt(zh ? $"{snapshot.NetworkInterfaces} 个接口" : $"{snapshot.NetworkInterfaces} NIC",
            _subtitleFont, dim, 168, 186, 110, 13, StringAlignment.Far);
        UiIcons.ArrowDown(graphics, At(22, 205, 9, 11), ReceiveAccent);
        TextAt(_metrics[3].Value, _metricValueFont, receive, 35, 203, 102, 15);
        UiIcons.ArrowUp(graphics, At(158, 205, 9, 11), SendAccent);
        TextAt(_metrics[4].Value, _metricValueFont, send, 171, 203, 107, 15);
        graphics.DrawLine(innerDivider, body.X + 22f, body.Y + 222f + dy, body.X + 278f, body.Y + 222f + dy);
        if (history is null)
        {
            TextAt(snapshot.NetworkHistorySaveFailed
                    ? (zh ? "流量记录待保存" : "Traffic checkpoint pending")
                    : (zh ? "等待流量计数" : "Waiting for traffic"),
                _subtitleFont, dim, 22, 227, 256, 13);
        }
        else
        {
            UiIcons.Traffic(graphics, At(22, 228, 10, 10), GraphiteMutedText);
            TextAt(NetworkUsageSampler.Total(history.TotalBytes), _subtitleFont, muted, 34, 227, 52, 13);
            UiIcons.ArrowDown(graphics, At(90, 229, 8, 9), ReceiveAccent);
            TextAt(NetworkUsageSampler.Total(history.ReceivedBytes), _subtitleFont, muted, 100, 227, 52, 13);
            UiIcons.ArrowUp(graphics, At(156, 229, 8, 9), SendAccent);
            TextAt(NetworkUsageSampler.Total(history.SentBytes), _subtitleFont, muted, 166, 227, 52, 13);
            TextAt(TotalsSince(history.Since, snapshot.CapturedAt), _subtitleFont, dim, 212, 227, 66, 13, StringAlignment.Far);
        }

        _lastModelSummaryTooltipBounds = RectangleF.Empty;
        if (_sessionsVisible)
        {
            var sessionTop = 40f;
            var sessionHeight = (LiveRateBodyHeight + tokenSectionHeight) - sessionTop - 10f;
            var sessRect = new RectangleF(body.X + rightX, body.Y + sessionTop, rightWidth, sessionHeight);
            _sessionsPanelBounds = sessRect;
            using (var path = RoundedRectangle(sessRect, 8.5f))
            using (var fill = new SolidBrush(GraphiteCardSurface))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(cardBorder, path);
            }
            DrawSessions(graphics, sessRect, hero, primary, muted, dim);
        }
        else
        {
            _sessionsPanelBounds = RectangleF.Empty;
            _modelSummaryBadgeBounds = RectangleF.Empty;
            _modelSummaryStripBounds = RectangleF.Empty;
            _modelChipTargets.Clear();
            _scrollbarTrackBounds = RectangleF.Empty;
            _scrollbarThumbBounds = RectangleF.Empty;
            _scrollbarHitBounds = RectangleF.Empty;
        }

        if (hoverTip is null && _hoverRateBreakdownLabel is { Length: > 0 } && _hoverRateBreakdownTargetBounds.Width > 0)
        {
            hoverTip = _hoverRateBreakdownLabel;
            hoverTarget = _hoverRateBreakdownTargetBounds;
            hoverAccent = _hoverRateBreakdownAccent;
        }
        var hasOtherTooltip = hoverTip is { Length: > 0 } && hoverTarget.Width > 0;
        // DrawSessions has rebuilt the chip bounds for this sample. The pointer can remain stationary between samples.
        _modelHover = hasOtherTooltip ? null : ResolveModelHover(_modelHoverPoint);
        if (hasOtherTooltip)
        {
            DrawHeatmapHoverOverlay(graphics, body, hoverTip!, hoverTarget, hoverAccent);
        }
        else if (_modelHover is { } modelHover)
        {
            DrawModelSummaryHoverOverlay(graphics, _sessionsPanelBounds, modelHover);
        }
    }

    private bool IsProviderActiveToday(string providerId)
    {
        if (_content?.ProviderBreakdown?.For(TokenBreakdownPeriod.Today)
                .Any(s => string.Equals(s.ProviderId, providerId, StringComparison.Ordinal) && s.Tokens > 0) == true)
            return true;
        var live = _content?.Snapshot.CurrentLiveRate;
        if (live?.ProviderRates.Any(r => string.Equals(r.ProviderId, providerId, StringComparison.Ordinal)
                && (r.Measured > 0 || r.Estimated > 0)) == true)
            return true;
        if (live?.ProviderStatuses.TryGetValue(providerId, out var status) == true
            && (status.Measured > 0 || status.Estimated > 0 || status.Generating > 0 || status.Tools > 0))
            return true;
        return false;
    }

    private void DrawScopePills(Graphics graphics, RectangleF body, float minLeft, float maxRight, Brush hero, Brush muted, Brush dim)
    {
        _scopePillTargets.Clear();
        var providers = AvailableScopeProviders();
        if (providers.Count < 2) return;

        var zh = _text.IsChinese;
        var items = new List<(string? Id, string Label, Color Accent, bool ShowDot, bool ActiveToday)>(providers.Count + 1)
        {
            (null, zh ? "全部" : "All", ProviderAccent(string.Empty), false, true),
        };
        foreach (var (id, name) in providers)
            items.Add((id, name, ProviderAccent(id), true, IsProviderActiveToday(id)));

        const float pillH = 16f;
        const float padX = 2f;
        const float gap = 2f;
        var maxTrayW = Math.Max(80f, maxRight - minLeft);
        var widths = new List<(string? Id, string Label, Color Accent, bool ShowDot, bool ActiveToday, float Width)>(items.Count);
        var contentW = 0f;
        foreach (var item in items)
        {
            var textW = (float)Math.Ceiling(graphics.MeasureString(item.Label, _subtitleFont).Width);
            var pillW = item.ShowDot ? (6f + 4.5f + 3.5f + textW + 6f) : (7f + textW + 7f);
            var nextW = contentW + (widths.Count > 0 ? gap : 0f) + pillW;
            if (nextW + padX * 2 > maxTrayW) break;
            widths.Add((item.Id, item.Label, item.Accent, item.ShowDot, item.ActiveToday, pillW));
            contentW = nextW;
        }
        if (widths.Count < 2) return;

        var trayW = contentW + padX * 2f;
        var trayLeft = Math.Max(minLeft, body.X + (body.Width - trayW) / 2f - 8f);
        if (trayLeft + trayW > maxRight) trayLeft = Math.Max(minLeft, maxRight - trayW);
        var trayRect = new RectangleF(trayLeft, body.Y + 8.5f, trayW, pillH + 4f);

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var trayPath = RoundedRectangle(trayRect, trayRect.Height / 2f))
        using (var trayFill = new SolidBrush(GraphiteTraySurface))
        using (var trayBorder = new Pen(GraphiteCardBorder, 1f))
        {
            graphics.FillPath(trayFill, trayPath);
            graphics.DrawPath(trayBorder, trayPath);
        }

        var x = trayRect.X + padX;
        var y = trayRect.Y + 2f;
        foreach (var item in widths)
        {
            var bounds = new RectangleF(x, y, item.Width, pillH);
            var active = string.Equals(_selectedProviderId, item.Id, StringComparison.Ordinal);
            var dragging = _dragActive && item.Id is not null && string.Equals(_dragCandidateProviderId, item.Id, StringComparison.Ordinal);
            var hovered = !_dragActive && _hoverLogicalPoint is { } pt && bounds.Contains(pt);

            if (dragging || active || hovered)
            {
                using var path = RoundedRectangle(bounds, pillH / 2f);
                var fillCol = dragging
                    ? UiTokens.Mix(GraphiteTraySurface, item.Accent, 0.30f)
                    : active
                        ? (item.Id is null ? GraphiteActivePillSurface : UiTokens.Mix(GraphiteTraySurface, item.Accent, 0.17f))
                        : Color.FromArgb(22, 255, 255, 255);
                var borderCol = dragging
                    ? Color.FromArgb(215, item.Accent)
                    : active
                        ? (item.Id is null ? GraphiteActivePillBorder : Color.FromArgb(115, item.Accent))
                        : Color.FromArgb(30, 255, 255, 255);
                using var fill = new SolidBrush(fillCol);
                using var border = new Pen(borderCol, dragging ? 1.35f : 1f);
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }

            var textBrush = dragging || active || hovered ? hero : (item.ActiveToday ? muted : dim);
            if (item.ShowDot)
            {
                var dotAlpha = dragging || active || hovered || item.ActiveToday ? 255 : 120;
                using var dotBrush = new SolidBrush(Color.FromArgb(dotAlpha, item.Accent));
                graphics.FillEllipse(dotBrush, bounds.X + 6f, bounds.Y + (pillH - 4.5f) / 2f, 4.5f, 4.5f);
                UiPaint.Text(graphics, item.Label, _subtitleFont, textBrush,
                    new RectangleF(bounds.X + 13.5f, bounds.Y, bounds.Width - 18f, pillH), StringAlignment.Near);
            }
            else
            {
                UiPaint.Text(graphics, item.Label, _subtitleFont, textBrush, bounds, StringAlignment.Center);
            }

            _scopePillTargets.Add((bounds, item.Id, item.Label));
            x += item.Width + gap;
        }
        graphics.SmoothingMode = smoothing;
    }

    private void DrawRateBreakdown(
        Graphics graphics,
        RectangleF body,
        SystemUsageSnapshot snapshot,
        Brush primary,
        Brush muted)
    {
        _rateBreakdownHitTargets.Clear();
        var live = snapshot.CurrentLiveRate;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            var totalMeasured = Math.Max(status.Measured, snapshot.CurrentOutputRate ?? status.Measured);
            var fraction = Math.Clamp(status.Measured / totalMeasured, 0.04d, 1d);
            var fillW = Math.Max(6f, (float)(_rateBarBounds.Width * fraction));
            var fillRect = new RectangleF(_rateBarBounds.X, _rateBarBounds.Y, fillW, _rateBarBounds.Height);
            var accent = ProviderAccent(scopedId);
            var state = graphics.Save();
            var smoothing = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var clipPath = RoundedRectangle(_rateBarBounds, 2.25f))
                graphics.SetClip(clipPath);
            using (var segBrush = new SolidBrush(accent))
                graphics.FillRoundedRectangle(segBrush, fillRect, 2.25f);
            graphics.SmoothingMode = smoothing;
            graphics.Restore(state);

            var sharePct = Math.Clamp(status.Measured * 100d / totalMeasured, 0d, 100d);
            var share = new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, sharePct);
            var hitRect = new RectangleF(fillRect.X, fillRect.Y - 3f, fillRect.Width, fillRect.Height + 6f);
            _rateBreakdownHitTargets.Add((hitRect, FormatRateBreakdownTooltip(share, live?.ProviderRates.Count ?? 1), accent));
            return;
        }

        if (snapshot.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
            return;

        var segments = LayoutRateBreakdownBar(_rateBarBounds, allShares);
        var allState = graphics.Save();
        var allSmoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var clipPath = RoundedRectangle(_rateBarBounds, 2.25f))
            graphics.SetClip(clipPath);
        foreach (var (share, rect) in segments)
        {
            using var segBrush = new SolidBrush(ProviderAccent(share.ProviderId));
            graphics.FillRectangle(segBrush, rect);
        }
        graphics.SmoothingMode = allSmoothing;
        graphics.Restore(allState);

        RebuildRateBreakdownBarHitTargets(segments, allShares.Count);

        var x = body.X + 22f;
        var y = body.Y + 95f;
        var maxX = body.X + 278f;
        var displayed = Math.Min(4, allShares.Count);
        var showSharePct = displayed <= 2;
        for (var i = 0; i < displayed; i++)
        {
            var share = allShares[i];
            var rateValue = share.Measured.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture);
            var text = showSharePct
                ? $"{share.DisplayName} {rateValue} ({FormatSharePercent(share.SharePercent, allShares.Count)})"
                : $"{share.DisplayName} {rateValue}";
            var textWidth = (float)Math.Ceiling(graphics.MeasureString(text, _subtitleFont).Width) + 1f;
            var dotWidth = 4.5f;
            var dotGap = 3f;
            var itemWidth = dotWidth + dotGap + textWidth;
            var itemX = (displayed == 2 && i == 1) ? Math.Max(x, maxX - itemWidth) : x;
            if (itemX + itemWidth > maxX && i > 0) break;

            var accent = ProviderAccent(share.ProviderId);
            var itemSmoothing = graphics.SmoothingMode;
            graphics.SmoothingMode = SmoothingMode.AntiAlias;
            using (var dotBrush = new SolidBrush(accent))
                graphics.FillEllipse(dotBrush, itemX, y + 4f, dotWidth, dotWidth);
            graphics.SmoothingMode = itemSmoothing;

            var availableTextWidth = Math.Max(1f, Math.Min(textWidth, maxX - (itemX + dotWidth + dotGap)));
            UiPaint.Text(graphics, text, _subtitleFont, muted,
                new RectangleF(itemX + dotWidth + dotGap, y, availableTextWidth, 13f), StringAlignment.Near);
            _rateBreakdownHitTargets.Add((
                new RectangleF(itemX, y, dotWidth + dotGap + availableTextWidth, 13f),
                FormatRateBreakdownTooltip(share, allShares.Count),
                accent));

            x = itemX + itemWidth + 6f;
        }
    }

    private void RebuildRateBreakdownBarHitTargets()
    {
        _rateBreakdownHitTargets.Clear();
        var snapshot = _content?.Snapshot;
        var live = snapshot?.CurrentLiveRate;
        if (_rateBarBounds.Width <= 0) return;
        if (_selectedProviderId is { } scopedId)
        {
            var status = SelectedProviderLiveStatus(live);
            if (status is not { Measured: > 0 }) return;
            var totalMeasured = Math.Max(status.Measured, snapshot?.CurrentOutputRate ?? status.Measured);
            var fraction = Math.Clamp(status.Measured / totalMeasured, 0.04d, 1d);
            var fillW = Math.Max(6f, (float)(_rateBarBounds.Width * fraction));
            var sharePct = Math.Clamp(status.Measured * 100d / totalMeasured, 0d, 100d);
            var share = new ProviderOutputRateShare(scopedId, status.DisplayName, status.Measured, status.Estimated, sharePct);
            _rateBreakdownHitTargets.Add((
                new RectangleF(_rateBarBounds.X, _rateBarBounds.Y - 3f, fillW, _rateBarBounds.Height + 6f),
                FormatRateBreakdownTooltip(share, live?.ProviderRates.Count ?? 1),
                ProviderAccent(scopedId)));
            return;
        }
        if (snapshot?.CurrentOutputRate is not > 0 || live?.ProviderRates is not { Count: > 0 } allShares)
            return;
        var segments = LayoutRateBreakdownBar(_rateBarBounds, allShares);
        RebuildRateBreakdownBarHitTargets(segments, allShares.Count);
    }

    private void RebuildRateBreakdownBarHitTargets(
        IReadOnlyList<(ProviderOutputRateShare Share, RectangleF Rect)> segments,
        int providerCount)
    {
        foreach (var (share, rect) in segments)
        {
            var hitRect = new RectangleF(rect.X, rect.Y - 3f, rect.Width, rect.Height + 6f);
            _rateBreakdownHitTargets.Add((hitRect, FormatRateBreakdownTooltip(share, providerCount), ProviderAccent(share.ProviderId)));
        }
    }

    private static string FormatRateBreakdownTooltip(ProviderOutputRateShare share, int providerCount) =>
        $"{share.DisplayName} · {FormatSharePercent(share.SharePercent, providerCount)} · {share.Measured.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)} tok/s";

    private static string FormatCompactRate(double rate) =>
        rate >= 100
            ? rate.ToString("0", System.Globalization.CultureInfo.InvariantCulture)
            : rate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture);

    internal static IReadOnlyList<(ProviderOutputRateShare Share, RectangleF Rect)> LayoutRateBreakdownBar(
        RectangleF barBounds,
        IReadOnlyList<ProviderOutputRateShare> shares)
    {
        var count = Math.Min(4, shares.Count);
        if (count == 0 || barBounds.Width <= 0 || barBounds.Height <= 0) return [];

        double total = 0;
        for (var i = 0; i < count; i++)
            total += Math.Max(0d, shares[i].Measured);
        if (total <= 0) return [];

        var gap = count > 1 ? 1.5f : 0f;
        var usable = Math.Max(1f, barBounds.Width - (count - 1) * gap);
        var minWidth = count > 1 ? Math.Min(5f, usable / count) : usable;

        var widths = new float[count];
        var deficit = 0f;
        var spareCapacity = 0f;
        for (var i = 0; i < count; i++)
        {
            var raw = (float)(usable * (Math.Max(0d, shares[i].Measured) / total));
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

        var result = new (ProviderOutputRateShare, RectangleF)[count];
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
}
