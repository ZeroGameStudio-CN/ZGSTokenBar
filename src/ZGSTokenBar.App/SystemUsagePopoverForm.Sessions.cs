using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class SystemUsagePopoverForm
{
    /// <summary>
    /// Active conversations with their own live tok/s on line 1 and model + cache + tokens on line 2.
    /// First-token latency is drawn only when recorded (never as an empty placeholder dash).
    /// </summary>
    private void DrawSessions(Graphics graphics, RectangleF panel, Brush hero, Brush primary, Brush muted, Brush dim)
    {
        _modelSummaryBadgeBounds = RectangleF.Empty;
        _modelSummaryStripBounds = RectangleF.Empty;
        _modelChipTargets.Clear();
        _scrollbarTrackBounds = RectangleF.Empty;
        _scrollbarThumbBounds = RectangleF.Empty;
        _scrollbarHitBounds = RectangleF.Empty;

        var zh = _text.IsChinese;
        string heading;
        int badgeCount;
        if (_selectedProviderId is { } scopeId)
        {
            var name = ProviderDisplayName(scopeId);
            heading = _sessionsRecent
                ? (zh ? $"{name} 最近会话" : $"{name} recent")
                : (zh ? $"{name} 活跃会话" : $"{name} active");
            badgeCount = _sessionsRecent ? _sessions.Length : _activeSessionCount;
        }
        else
        {
            heading = _sessionsRecent
                ? (zh ? "最近会话" : "Recent chats")
                : (zh ? "活跃会话" : "Active chats");
            badgeCount = _sessionsRecent ? _sessions.Length : _activeSessionCount;
        }
        const float pad = 11f;
        const float speedWidth = 58f;
        const float footerHeight = 20f;
        var sortHint = _sessionsRecent
            ? (zh ? "按最近" : "Recent")
            : (zh ? "按速率 ↓" : "By rate ↓");
        var sortW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(sortHint, _subtitleFont).Width) + 2f, 36f, 62f);
        var sortLeft = panel.Right - pad - sortW;

        var headingW = Math.Min(panel.Width - pad * 2 - sortW - 60f, (float)Math.Ceiling(graphics.MeasureString(heading, _metricLabelFont).Width) + 2f);
        UiPaint.Text(graphics, heading, _metricLabelFont, hero,
            new RectangleF(panel.X + pad, panel.Y + 8f, headingW, 15f), StringAlignment.Near);
        var countText = badgeCount.ToString(System.Globalization.CultureInfo.InvariantCulture);
        var countW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(countText, _subtitleFont).Width) + 10f, 20f, 38f);
        var countRect = new RectangleF(panel.X + pad + headingW + 5f, panel.Y + 8.5f, countW, 14f);
        using (var countPath = RoundedRectangle(countRect, 7f))
        using (var countFill = new SolidBrush(GraphiteTileSurface))
        using (var countBorder = new Pen(GraphiteTileBorder, 1f))
        {
            graphics.FillPath(countFill, countPath);
            graphics.DrawPath(countBorder, countPath);
        }
        UiPaint.Text(graphics, countText, _subtitleFont, primary, countRect, StringAlignment.Center);

        if (_modelSummary.KnownModelCount > 0)
        {
            var modelBadgeText = zh
                ? $"{_modelSummary.KnownModelCount} 模型"
                : (_modelSummary.KnownModelCount == 1 ? "1 model" : $"{_modelSummary.KnownModelCount} models");
            var modelBadgeW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(modelBadgeText, _subtitleFont).Width) + 10f, 32f, 72f);
            var modelBadgeX = countRect.Right + 4f;
            if (modelBadgeX + modelBadgeW <= sortLeft - 6f)
            {
                _modelSummaryBadgeBounds = new RectangleF(modelBadgeX, panel.Y + 8.5f, modelBadgeW, 14f);
                var badgeHovered = _hoverLogicalPoint is { } bpt && _modelSummaryBadgeBounds.Contains(bpt);
                var badgeAccent = _selectedProviderId is { } badgeScope ? ProviderAccent(badgeScope) : RecordedAccent;
                using var mPath = RoundedRectangle(_modelSummaryBadgeBounds, 7f);
                using var mFill = new SolidBrush(badgeHovered
                    ? UiTokens.Mix(GraphiteTileSurface, badgeAccent, 0.16f)
                    : GraphiteTileSurface);
                using var mBorder = new Pen(badgeHovered ? Color.FromArgb(110, badgeAccent) : GraphiteTileBorder, 1f);
                graphics.FillPath(mFill, mPath);
                graphics.DrawPath(mBorder, mPath);
                UiPaint.Text(graphics, modelBadgeText, _subtitleFont, badgeHovered ? hero : muted, _modelSummaryBadgeBounds, StringAlignment.Center);
            }
        }

        UiPaint.Text(graphics, sortHint, _subtitleFont, dim,
            new RectangleF(sortLeft, panel.Y + 9f, sortW, 13f), StringAlignment.Far);

        using var rowDivider = new Pen(GraphiteDivider, 1f);
        if (_sessions.Length == 0)
        {
            _sessionVisibleCount = 0;
            _sessionMaxScroll = 0;
            var emptyText = _selectedProviderId is { } emptyScope
                ? (zh ? $"当前无活跃 {ProviderDisplayName(emptyScope)} 会话" : $"No active {ProviderDisplayName(emptyScope)} chats")
                : (zh ? "暂无会话读数" : "No chat data yet");
            UiPaint.Text(graphics, emptyText, _detailFont, dim,
                new RectangleF(panel.X + pad, panel.Y + SessionHeaderHeight + 16f, panel.Width - pad * 2, 18f), StringAlignment.Center);
            return;
        }

        var hasModelStrip = _modelSummary.Models.Count > 0;
        if (hasModelStrip)
        {
            DrawModelSummaryStrip(graphics, panel, pad, hero, primary, muted, dim);
            graphics.DrawLine(rowDivider, panel.X + pad, panel.Y + 48.5f, panel.Right - pad, panel.Y + 48.5f);
        }

        var listTop = panel.Y + (hasModelStrip ? SessionHeaderWithModelStripHeight : SessionHeaderHeight);
        var listBottom = panel.Bottom - footerHeight - 4f;
        var listHeight = Math.Max(SessionRowHeight, listBottom - listTop);
        var fitCount = Math.Max(1, (int)Math.Floor(listHeight / SessionRowHeight));
        _sessionVisibleCapacity = fitCount;
        _sessionMaxScroll = Math.Max(0, _displayedSessions.Length - fitCount);
        _sessionScrollIndex = Math.Clamp(_sessionScrollIndex, 0, _sessionMaxScroll);
        var visibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), fitCount);
        _sessionVisibleCount = visibleCount;
        var isScrollable = _sessionMaxScroll > 0;
        var rowPitch = isScrollable
            ? listHeight / fitCount
            : (visibleCount > 0 ? Math.Clamp(listHeight / visibleCount, 34f, 41f) : SessionRowHeight);

        var contentRight = panel.Right - pad - (isScrollable ? 8f : 0f);
        var hasNumberedInstance = _displayedSessions.Any(s => s.InstanceNumber > 0 || (s.InstanceLabel is { Length: > 5 }));
        var chipWidth = hasNumberedInstance ? 62f : 50f;
        var chipLeft = panel.X + pad;
        var speedLeft = contentRight - speedWidth;
        var titleLeft = chipLeft + chipWidth + 6f;
        var titleWidth = Math.Max(48f, speedLeft - 6f - titleLeft);

        using var topSpeedBrush = new SolidBrush(TopSpeedAccent);
        using var midSpeedBrush = new SolidBrush(GraphiteHeroText);
        using var lowSpeedBrush = new SolidBrush(Color.FromArgb(166, 174, 191));
        using var recorded = new SolidBrush(RecordedAccent);
        using var estimated = new SolidBrush(EstimateAccent);
        using var cacheHiBrush = new SolidBrush(RecordedAccent);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };
        using var chipLabel = new StringFormat(StringFormatFlags.NoWrap)
        {
            Alignment = StringAlignment.Center,
            LineAlignment = StringAlignment.Center,
            Trimming = StringTrimming.EllipsisCharacter,
        };

        for (var index = 0; index < visibleCount; index++)
        {
            var absIndex = _sessionScrollIndex + index;
            var turn = _displayedSessions[absIndex];
            var top = listTop + index * rowPitch;
            if (index > 0) graphics.DrawLine(rowDivider, panel.X + pad, top - 1f, contentRight, top - 1f);
            var live = turn.LiveRate is { Total: > 0 } rate ? rate : null;

            // Line 1: mini quota-ring chip · trimmed title · right-aligned live speed.
            var instanceLabel = string.IsNullOrWhiteSpace(turn.InstanceLabel)
                ? (turn.InstanceNumber > 0 ? $"Codex · {turn.InstanceNumber}" : "Codex")
                : turn.InstanceLabel;
            var ringColor = turn.InstanceRemainingPercent is not null
                ? InstanceRingColor(turn.InstanceRemainingPercent)
                : ProviderSessionAccent(turn.ProviderId);
            var chip = new RectangleF(chipLeft, top + 2.5f, chipWidth, 15f);
            using (var path = RoundedRectangle(chip, 4.5f))
            using (var chipFill = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, ringColor, 0.14f)))
            using (var chipBorder = new Pen(Color.FromArgb(72, ringColor), 1f))
            {
                graphics.FillPath(chipFill, path);
                graphics.DrawPath(chipBorder, path);
            }
            DrawInstanceRing(graphics, new RectangleF(chip.X + 2.5f, chip.Y + 1.5f, 12f, 12f), turn.InstanceRemainingPercent, ringColor, turn.ProviderId);
            using (var chipText = new SolidBrush(ringColor))
            {
                graphics.DrawString(instanceLabel, _subtitleFont, chipText,
                    new RectangleF(chip.X + 15.5f, chip.Y, chip.Width - 17.5f, chip.Height), chipLabel);
            }

            graphics.DrawString(_text.CodexTurnName(turn), _detailFont, primary,
                new RectangleF(titleLeft, top + 2.5f, titleWidth, 15f), trimmed);

            string speed;
            Brush speedBrush;
            var speedFont = _tableValueFont;
            if (live is { HasRecordedResponse: true })
            {
                speed = $"{live.Measured.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
                speedBrush = live.Estimated > 0
                    ? estimated
                    : absIndex == 0 ? topSpeedBrush : absIndex <= 4 ? midSpeedBrush : lowSpeedBrush;
            }
            else if (live is not null || turn.State == "running")
            {
                if (IsExternalProvider(turn.ProviderId) && turn.State == "running")
                {
                    speed = zh ? "运行中" : "Running";
                    speedBrush = recorded;
                }
                else
                {
                    speed = zh ? "待记录" : "No sample";
                    speedBrush = dim;
                }
                speedFont = _subtitleFont;
            }
            else if (turn.OutputTokensPerSecond is { } avg && double.IsFinite(avg) && avg > 0)
            {
                speed = $"{avg.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
                speedBrush = muted;
                speedFont = _subtitleFont;
            }
            else
            {
                speed = "—";
                speedBrush = dim;
                speedFont = _subtitleFont;
            }
            UiPaint.Text(graphics, speed, speedFont, speedBrush,
                new RectangleF(speedLeft, top + 2f, speedWidth, 16f), StringAlignment.Far);

            // Line 2: model · effort on left; only present metadata on right (omit absent first-token latency).
            var metricsTop = top + 19f;
            var cursorRight = contentRight;
            var total = Math.Max(0, turn.OutputTokens) + Math.Max(0, turn.InputTokens ?? 0);
            var totalText = turn.InputTokens is null && turn.OutputTokens <= 0
                ? null
                : NativeText.FormatTokenCount(total);
            if (totalText is not null)
            {
                var tw = (float)Math.Ceiling(graphics.MeasureString(totalText, _subtitleFont).Width) + 2f;
                var segW = 12f + tw;
                var segX = cursorRight - segW;
                UiIcons.Tokens(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), GraphiteMutedText);
                UiPaint.Text(graphics, totalText, _subtitleFont, muted,
                    new RectangleF(segX + 11.5f, metricsTop, tw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            if (turn.CacheHitPercent is { } cacheHit)
            {
                var cacheText = NativeText.FormatCacheHitPercent(cacheHit);
                var cw = (float)Math.Ceiling(graphics.MeasureString(cacheText, _subtitleFont).Width) + 2f;
                var segW = 12f + cw;
                var segX = cursorRight - segW;
                var cacheCol = cacheHit >= 95 ? RecordedAccent : GraphiteSecondaryText;
                UiIcons.Cache(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), cacheCol);
                UiPaint.Text(graphics, cacheText, _subtitleFont, cacheHit >= 95 ? cacheHiBrush : muted,
                    new RectangleF(segX + 11.5f, metricsTop, cw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            if (turn.FirstTokenSeconds is { } seconds && double.IsFinite(seconds) && seconds >= 0)
            {
                var firstText = (seconds < 10
                    ? seconds.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)
                    : seconds.ToString("0", System.Globalization.CultureInfo.InvariantCulture)) + "s";
                var fw = (float)Math.Ceiling(graphics.MeasureString(firstText, _subtitleFont).Width) + 2f;
                var segW = 12f + fw;
                var segX = cursorRight - segW;
                UiIcons.Clock(graphics, new RectangleF(segX, metricsTop + 2f, 9.5f, 9.5f), GraphiteMutedText);
                UiPaint.Text(graphics, firstText, _subtitleFont, muted,
                    new RectangleF(segX + 11.5f, metricsTop, fw, 13f), StringAlignment.Near);
                cursorRight = segX - 8f;
            }

            var modelEffort = string.IsNullOrWhiteSpace(turn.Model) && string.IsNullOrWhiteSpace(turn.Effort)
                ? "—"
                : string.IsNullOrWhiteSpace(turn.Effort) ? turn.Model ?? "—"
                : string.IsNullOrWhiteSpace(turn.Model) ? turn.Effort
                : $"{turn.Model} · {turn.Effort}";
            var modelLeft = panel.X + pad;
            var modelWidth = Math.Max(48f, cursorRight - modelLeft);
            graphics.DrawString(modelEffort, _subtitleFont, dim,
                new RectangleF(modelLeft, metricsTop, modelWidth, 13f), trimmed);
        }

        if (isScrollable)
            DrawSessionScrollbar(graphics, panel, listTop, listBottom);

        // Subtle footer strip aligning bottom rhythm cleanly with Card 4 on the left.
        var footY = panel.Bottom - footerHeight;
        graphics.DrawLine(rowDivider, panel.X + pad, footY - 1f, panel.Right - pad, footY - 1f);
        var liveLabel = zh ? "实时刷新 1s" : "Live 1s";
        var liveW = (float)Math.Ceiling(graphics.MeasureString(liveLabel, _subtitleFont).Width) + 2f;
        var liveX = panel.Right - pad - liveW;

        var totalScopeCount = Math.Max(_sessions.Length, badgeCount);
        var startNum = visibleCount > 0 ? _sessionScrollIndex + 1 : 0;
        var endNum = _sessionScrollIndex + visibleCount;
        string shownLabel;
        if (_hasModelFilter)
        {
            shownLabel = isScrollable
                ? (zh ? $"筛选 {startNum}–{endNum} / {_displayedSessions.Length} (共 {totalScopeCount})"
                      : $"Filtered {startNum}–{endNum} / {_displayedSessions.Length} of {totalScopeCount}")
                : (zh ? $"已筛选 {visibleCount} / {totalScopeCount} 会话"
                      : $"Filtered {visibleCount} / {totalScopeCount}");
        }
        else if (isScrollable)
        {
            shownLabel = zh
                ? $"显示 {startNum}–{endNum} / {_displayedSessions.Length} 会话 · 滚轮"
                : $"Showing {startNum}–{endNum} / {_displayedSessions.Length} · Scroll";
        }
        else
        {
            shownLabel = zh
                ? $"显示 {visibleCount}/{totalScopeCount} 会话"
                : $"Showing {visibleCount}/{totalScopeCount}";
        }
        var shownWidth = Math.Max(80f, liveX - 14f - (panel.X + pad));
        UiPaint.Text(graphics, shownLabel, _subtitleFont, dim,
            new RectangleF(panel.X + pad, footY + 2f, shownWidth, 15f), StringAlignment.Near);
        using (var liveDotBrush = new SolidBrush(ProviderAccent(ExternalProviderTokenLedger.CodexProviderId)))
            graphics.FillEllipse(liveDotBrush, liveX - 8f, footY + 7.5f, 4.5f, 4.5f);
        UiPaint.Text(graphics, liveLabel, _subtitleFont, dim,
            new RectangleF(liveX, footY + 2f, liveW, 15f), StringAlignment.Far);
    }

    private void DrawModelSummaryStrip(
        Graphics graphics,
        RectangleF panel,
        float pad,
        Brush hero,
        Brush primary,
        Brush muted,
        Brush dim)
    {
        var buckets = _modelSummary.Models;
        if (buckets.Count == 0) return;

        var zh = _text.IsChinese;
        const float chipH = 16f;
        const float gap = 4f;
        var stripY = panel.Y + 28f;
        var stripX = panel.X + pad;
        var availW = Math.Max(60f, panel.Width - pad * 2);
        _modelSummaryStripBounds = new RectangleF(stripX, stripY, availW, chipH);

        // Keep natural count-descending order, promoting an active model filter only if it would otherwise overflow.
        var ordered = new List<ConversationModelBucket>(buckets);
        var measured = new List<(ConversationModelBucket Bucket, string Name, string CountText, float CountW, float ChromeW, float NaturalW)>(ordered.Count);
        float totalNatural = 0f;
        foreach (var bucket in ordered)
        {
            var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
            var countText = bucket.SessionCount.ToString(System.Globalization.CultureInfo.InvariantCulture);
            var nameW = (float)Math.Ceiling(graphics.MeasureString(name, _subtitleFont).Width) + 1f;
            var countW = (float)Math.Ceiling(graphics.MeasureString(countText, _subtitleFont).Width) + 1f;
            var chromeW = 6f + 4.5f + 3.5f + 5f + countW + 6f;
            var naturalW = chromeW + nameW;
            measured.Add((bucket, name, countText, countW, chromeW, naturalW));
            totalNatural += naturalW;
        }
        totalNatural += Math.Max(0, measured.Count - 1) * gap;

        var layout = new List<(ConversationModelBucket Bucket, string Name, string CountText, float CountW, float Width)>(measured.Count);
        var overflowCount = 0;
        if (totalNatural <= availW)
        {
            foreach (var item in measured)
                layout.Add((item.Bucket, item.Name, item.CountText, item.CountW, item.NaturalW));
        }
        else if (measured.Count == 1)
        {
            var only = measured[0];
            layout.Add((only.Bucket, only.Name, only.CountText, only.CountW, Math.Min(availW, only.NaturalW)));
        }
        else if (measured.Count == 2)
        {
            var first = measured[0];
            var second = measured[1];
            var pairBudget = availW - gap;
            var half = pairBudget / 2f;
            float w0, w1;
            if (first.NaturalW <= half)
            {
                w0 = first.NaturalW;
                w1 = Math.Max(48f, Math.Min(second.NaturalW, pairBudget - w0));
            }
            else if (second.NaturalW <= half)
            {
                w1 = second.NaturalW;
                w0 = Math.Max(48f, Math.Min(first.NaturalW, pairBudget - w1));
            }
            else
            {
                w0 = half;
                w1 = pairBudget - half;
            }
            layout.Add((first.Bucket, first.Name, first.CountText, first.CountW, w0));
            layout.Add((second.Bucket, second.Name, second.CountText, second.CountW, w1));
        }
        else
        {
            const float overflowPillW = 28f;
            var usedW = 0f;
            for (var i = 0; i < measured.Count; i++)
            {
                var item = measured[i];
                var remainingAfter = measured.Count - i - 1;
                var reserve = remainingAfter > 0 ? (gap + overflowPillW) : 0f;
                var leadGap = layout.Count > 0 ? gap : 0f;
                var maxHere = availW - usedW - leadGap - reserve;
                var capW = Math.Min(item.NaturalW, 132f);
                var minChipW = Math.Max(item.ChromeW + 24f, 56f);
                if (layout.Count > 0 && maxHere < minChipW)
                {
                    overflowCount = measured.Count - i;
                    break;
                }
                var width = Math.Clamp(capW, Math.Min(minChipW, Math.Max(40f, maxHere)), Math.Max(40f, maxHere));
                layout.Add((item.Bucket, item.Name, item.CountText, item.CountW, width));
                usedW += leadGap + width;
            }

            if (overflowCount > 0 && _hasModelFilter
                && !layout.Any(entry => MatchesModelKey(entry.Bucket.Model, _selectedModelFilter)))
            {
                var selectedIdx = measured.FindIndex(item => MatchesModelKey(item.Bucket.Model, _selectedModelFilter));
                if (selectedIdx >= 0 && layout.Count > 0)
                {
                    var selectedItem = measured[selectedIdx];
                    var lastWidth = layout[^1].Width;
                    layout[^1] = (selectedItem.Bucket, selectedItem.Name, selectedItem.CountText, selectedItem.CountW, lastWidth);
                }
            }
        }

        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };
        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        var x = stripX;
        foreach (var item in layout)
        {
            var rect = new RectangleF(x, stripY, item.Width, chipH);
            var accent = item.Bucket.Model is { Length: > 0 } modelName
                ? ModelIdentityColors.Model(modelName)
                : GraphiteSecondaryText;
            var selected = _hasModelFilter && MatchesModelKey(item.Bucket.Model, _selectedModelFilter);
            var hovered = !_dragActive && !_scrollbarDragging && _hoverLogicalPoint is { } pt && rect.Contains(pt);

            using (var path = RoundedRectangle(rect, 4.5f))
            using (var fill = new SolidBrush(selected
                ? UiTokens.Mix(GraphiteTraySurface, accent, 0.22f)
                : hovered
                    ? Color.FromArgb(24, 255, 255, 255)
                    : GraphiteTileSurface))
            using (var border = new Pen(selected
                ? Color.FromArgb(145, accent)
                : hovered
                    ? Color.FromArgb(80, accent)
                    : GraphiteTileBorder, 1f))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }

            using (var dotBrush = new SolidBrush(accent))
                graphics.FillEllipse(dotBrush, rect.X + 6f, rect.Y + (chipH - 4.5f) / 2f, 4.5f, 4.5f);

            var countX = rect.Right - 6f - item.CountW;
            var nameX = rect.X + 14f;
            var nameW = Math.Max(12f, countX - 4f - nameX);
            graphics.DrawString(item.Name, _subtitleFont, selected || hovered ? primary : muted,
                new RectangleF(nameX, rect.Y, nameW, chipH), trimmed);
            UiPaint.Text(graphics, item.CountText, _subtitleFont, selected ? hero : primary,
                new RectangleF(countX, rect.Y, item.CountW, chipH), StringAlignment.Far);

            _modelChipTargets.Add((rect, item.Bucket.Model, item.Bucket, false));
            x += item.Width + gap;
        }

        if (overflowCount > 0)
        {
            var overflowText = $"+{overflowCount}";
            var overflowW = Math.Clamp((float)Math.Ceiling(graphics.MeasureString(overflowText, _subtitleFont).Width) + 10f, 24f, Math.Max(24f, stripX + availW - x));
            var rect = new RectangleF(x, stripY, overflowW, chipH);
            var hovered = !_dragActive && !_scrollbarDragging && _hoverLogicalPoint is { } pt && rect.Contains(pt);
            using (var path = RoundedRectangle(rect, 4.5f))
            using (var fill = new SolidBrush(hovered ? Color.FromArgb(26, 255, 255, 255) : GraphiteTileSurface))
            using (var border = new Pen(hovered ? GraphiteActivePillBorder : GraphiteTileBorder, 1f))
            {
                graphics.FillPath(fill, path);
                graphics.DrawPath(border, path);
            }
            UiPaint.Text(graphics, overflowText, _subtitleFont, hovered ? hero : muted, rect, StringAlignment.Center);
            _modelChipTargets.Add((rect, null, null, true));
        }

        graphics.SmoothingMode = smoothing;
    }

    private void DrawSessionScrollbar(Graphics graphics, RectangleF panel, float listTop, float listBottom)
    {
        if (_sessionMaxScroll <= 0 || _displayedSessions.Length <= _sessionVisibleCapacity) return;

        const float trackW = 3.5f;
        var trackX = panel.Right - 7.5f;
        var trackTop = listTop + 2f;
        var trackH = Math.Max(24f, listBottom - listTop - 4f);
        _scrollbarTrackBounds = new RectangleF(trackX, trackTop, trackW, trackH);
        _scrollbarHitBounds = new RectangleF(panel.Right - 13f, trackTop - 2f, 12f, trackH + 4f);

        var thumbRatio = Math.Clamp(_sessionVisibleCapacity / (float)_displayedSessions.Length, 0.14f, 1f);
        var thumbH = Math.Clamp(trackH * thumbRatio, 22f, trackH);
        var scrollFrac = _sessionMaxScroll > 0 ? _sessionScrollIndex / (float)_sessionMaxScroll : 0f;
        var thumbY = trackTop + (trackH - thumbH) * scrollFrac;
        _scrollbarThumbBounds = new RectangleF(trackX, thumbY, trackW, thumbH);

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var trackBrush = new SolidBrush(Color.FromArgb(14, 255, 255, 255)))
            graphics.FillRoundedRectangle(trackBrush, _scrollbarTrackBounds, trackW / 2f);
        var thumbColor = _scrollbarDragging
            ? Color.FromArgb(165, 214, 222, 236)
            : _scrollbarHover
                ? Color.FromArgb(120, 192, 202, 220)
                : Color.FromArgb(66, 166, 174, 191);
        using (var thumbBrush = new SolidBrush(thumbColor))
            graphics.FillRoundedRectangle(thumbBrush, _scrollbarThumbBounds, trackW / 2f);
        graphics.SmoothingMode = smoothing;
    }

    private void DrawModelSummaryHoverOverlay(Graphics graphics, RectangleF panel, ModelHoverTarget hover)
    {
        var (target, hoveredBucket, accent) = hover;
        if (hoveredBucket is not null)
        {
            DrawSingleModelHoverOverlay(graphics, panel, target, accent, hoveredBucket);
            return;
        }

        var zh = _text.IsChinese;
        var headerText = _modelSummary.KnownModelCount > 0
            ? (zh ? $"模型汇总 · {_modelSummary.TotalSessions} 会话 · {_modelSummary.KnownModelCount} 模型"
                  : $"Models · {_modelSummary.TotalSessions} {(_modelSummary.TotalSessions == 1 ? "chat" : "chats")} · {_modelSummary.KnownModelCount} {(_modelSummary.KnownModelCount == 1 ? "model" : "models")}")
            : (zh ? $"会话汇总 · {_modelSummary.TotalSessions} 会话"
                  : $"Chats · {_modelSummary.TotalSessions}");

        var showFooterHint = _modelSummary.Models.Count >= 2 || _hasModelFilter;
        var footerHint = _hasModelFilter
            ? (zh ? "再次点击已选标签取消筛选" : "Click active chip again to clear")
            : (zh ? "点击模型标签可按单个模型筛选" : "Click a model chip to filter");

        var cardY = target.Bottom + 5f;
        const float topPad = 7f;
        const float headerH = 16f;
        const float dividerGap = 6f;
        const float rowH = 17f;
        const float bottomPad = 6f;
        var footerH = showFooterHint ? 15f : 0f;
        var availHeight = Math.Max(60f, panel.Bottom - 6f - cardY);
        var maxRows = Math.Clamp((int)Math.Floor((availHeight - topPad - headerH - dividerGap - footerH - bottomPad) / rowH), 1, 10);

        var rows = new List<(string? ModelKey, string Name, string Stats, Color DotColor, bool Selected)>(Math.Min(_modelSummary.Models.Count, maxRows));
        static string FormatBucketStats(ConversationModelBucket bucket, bool isChinese)
        {
            var countPart = isChinese
                ? $"{bucket.SessionCount} 会话"
                : (bucket.SessionCount == 1 ? "1 chat" : $"{bucket.SessionCount} chats");
            if (bucket.LiveMeasuredRate > 0)
                return $"{countPart} · {bucket.LiveMeasuredRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            if (bucket.LiveEstimatedRate > 0)
                return $"{countPart} · ≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            return countPart;
        }

        if (_modelSummary.Models.Count <= maxRows)
        {
            foreach (var bucket in _modelSummary.Models)
            {
                var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
                var color = bucket.Model is { Length: > 0 } m ? ModelIdentityColors.Model(m) : GraphiteSecondaryText;
                var selected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
                rows.Add((bucket.Model, name, FormatBucketStats(bucket, zh), color, selected));
            }
        }
        else
        {
            var keep = Math.Max(1, maxRows - 1);
            for (var i = 0; i < keep; i++)
            {
                var bucket = _modelSummary.Models[i];
                var name = bucket.Model ?? (zh ? "未知模型" : "Unknown");
                var color = bucket.Model is { Length: > 0 } m ? ModelIdentityColors.Model(m) : GraphiteSecondaryText;
                var selected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
                rows.Add((bucket.Model, name, FormatBucketStats(bucket, zh), color, selected));
            }
            var rest = _modelSummary.Models.Skip(keep).ToArray();
            var restSessions = rest.Sum(b => b.SessionCount);
            var restMeasured = rest.Sum(b => b.LiveMeasuredRate);
            var restEstimated = rest.Sum(b => b.LiveEstimatedRate);
            var restBucket = new ConversationModelBucket(null, restSessions, restMeasured, restEstimated);
            var restName = zh ? $"其余 {rest.Length} 个模型" : $"+{rest.Length} more models";
            rows.Add((null, restName, FormatBucketStats(restBucket, zh), GraphiteMutedText, false));
        }

        var maxCardW = Math.Max(160f, panel.Width - 16f);
        var desiredW = (float)Math.Ceiling(graphics.MeasureString(headerText, _metricLabelFont).Width) + 22f;
        if (showFooterHint)
            desiredW = Math.Max(desiredW, (float)Math.Ceiling(graphics.MeasureString(footerHint, _subtitleFont).Width) + 22f);
        foreach (var row in rows)
        {
            var nw = (float)Math.Ceiling(graphics.MeasureString(row.Name, _detailFont).Width);
            var sw = (float)Math.Ceiling(graphics.MeasureString(row.Stats, _subtitleFont).Width);
            desiredW = Math.Max(desiredW, 20f + 12f + nw + 12f + sw);
        }
        var cardW = Math.Clamp(desiredW, Math.Min(210f, maxCardW), maxCardW);
        var cardH = topPad + headerH + dividerGap + rows.Count * rowH + footerH + bottomPad;

        var targetCenterX = target.X + target.Width / 2f;
        var cardX = Math.Clamp(targetCenterX - cardW / 2f, panel.X + 8f, panel.Right - 8f - cardW);
        var card = new RectangleF(cardX, cardY, cardW, cardH);
        _lastModelSummaryTooltipBounds = card;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(card.X, card.Y + 2f, card.Width, card.Height), 7f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        using var bgBrush = new SolidBrush(Color.FromArgb(255, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(130, accent), 1f);
        using (var cardPath = RoundedRectangle(card, 7f))
        {
            graphics.FillPath(bgBrush, cardPath);
            graphics.DrawPath(borderPen, cardPath);
        }

        var tipX = Math.Clamp(targetCenterX, card.X + 9f, card.Right - 9f);
        PointF[] fillTri = [new(tipX - 4f, card.Top + 0.6f), new(tipX + 4f, card.Top + 0.6f), new(tipX, card.Top - 3.6f)];
        graphics.FillPolygon(bgBrush, fillTri);
        graphics.DrawLine(borderPen, tipX - 4f, card.Top, tipX, card.Top - 3.6f);
        graphics.DrawLine(borderPen, tipX, card.Top - 3.6f, tipX + 4f, card.Top);

        using var heroBrush = new SolidBrush(GraphiteHeroText);
        using var primaryBrush = new SolidBrush(GraphitePrimaryText);
        using var mutedBrush = new SolidBrush(GraphiteSecondaryText);
        using var dimBrush = new SolidBrush(GraphiteMutedText);
        using var dividerPen = new Pen(GraphiteDivider, 1f);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };

        var innerX = card.X + 10f;
        var innerW = card.Width - 20f;
        UiPaint.Text(graphics, headerText, _metricLabelFont, heroBrush,
            new RectangleF(innerX, card.Y + topPad, innerW, headerH), StringAlignment.Near);
        var divY = card.Y + topPad + headerH + 2.5f;
        graphics.DrawLine(dividerPen, innerX, divY, card.Right - 10f, divY);

        var y = card.Y + topPad + headerH + dividerGap;
        foreach (var row in rows)
        {
            if (row.Selected)
            {
                using var selBrush = new SolidBrush(UiTokens.Mix(GraphiteTileSurface, row.DotColor, 0.16f));
                graphics.FillRoundedRectangle(selBrush, new RectangleF(card.X + 6f, y + 0.5f, card.Width - 12f, rowH - 1f), 4f);
            }
            using (var dotBrush = new SolidBrush(row.DotColor))
                graphics.FillEllipse(dotBrush, innerX, y + (rowH - 4.5f) / 2f, 4.5f, 4.5f);

            var statW = Math.Min(innerW * 0.52f, (float)Math.Ceiling(graphics.MeasureString(row.Stats, _subtitleFont).Width) + 2f);
            var nameW = Math.Max(36f, innerW - 10f - statW - 6f);
            graphics.DrawString(row.Name, _detailFont, row.Selected ? heroBrush : primaryBrush,
                new RectangleF(innerX + 9f, y, nameW, rowH), trimmed);
            UiPaint.Text(graphics, row.Stats, _subtitleFont, mutedBrush,
                new RectangleF(card.Right - 10f - statW, y, statW, rowH), StringAlignment.Far);
            y += rowH;
        }

        if (showFooterHint)
        {
            UiPaint.Text(graphics, footerHint, _subtitleFont, dimBrush,
                new RectangleF(innerX, y + 1f, innerW, footerH), StringAlignment.Near);
        }
        graphics.SmoothingMode = smoothing;
    }

    private void DrawSingleModelHoverOverlay(
        Graphics graphics,
        RectangleF panel,
        RectangleF target,
        Color accent,
        ConversationModelBucket bucket)
    {
        var zh = _text.IsChinese;
        var modelName = bucket.Model ?? (zh ? "未知模型" : "Unknown");
        var totalSessions = Math.Max(bucket.SessionCount, _modelSummary.TotalSessions);
        var sharePct = totalSessions > 0 ? bucket.SessionCount * 100d / totalSessions : 0d;
        var countShareText = _modelSummary.Models.Count > 1
            ? (zh
                ? $"{bucket.SessionCount}/{totalSessions} 会话 ({FormatCompactSharePercent(sharePct, _modelSummary.Models.Count)})"
                : $"{bucket.SessionCount}/{totalSessions} ({FormatCompactSharePercent(sharePct, _modelSummary.Models.Count)})")
            : (zh
                ? $"{bucket.SessionCount} 会话"
                : (bucket.SessionCount == 1 ? "1 chat" : $"{bucket.SessionCount} chats"));

        var details = new List<(string Label, string Value, Color? ValueAccent)>(4);
        var totalMeasuredRate = _modelSummary.Models.Sum(m => m.LiveMeasuredRate);
        if (bucket.LiveMeasuredRate > 0)
        {
            var rateText = $"{bucket.LiveMeasuredRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s";
            if (totalMeasuredRate > 0 && _modelSummary.Models.Count > 1)
            {
                var ratePct = Math.Clamp(bucket.LiveMeasuredRate * 100d / totalMeasuredRate, 0d, 100d);
                var pctStr = FormatSharePercent(ratePct, _modelSummary.Models.Count);
                rateText += zh ? $" · 占 {pctStr}" : $" · {pctStr}";
            }
            if (bucket.LiveEstimatedRate > 0)
                rateText += $" (+≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)})";
            details.Add((zh ? "实时速率" : "Live rate", rateText, RecordedAccent));
        }
        else if (bucket.LiveEstimatedRate > 0)
        {
            details.Add((zh ? "生成估算" : "Est. rate",
                $"≈{bucket.LiveEstimatedRate.ToString("0.#", System.Globalization.CultureInfo.InvariantCulture)} tok/s",
                EstimateAccent));
        }
        else if (bucket.RunningCount > 0)
        {
            details.Add((zh ? "当前状态" : "Status",
                zh ? $"运行中 ({bucket.RunningCount} 会话待记录)" : $"Running ({bucket.RunningCount} pending)",
                null));
        }

        if (bucket.Efforts.Count > 0)
        {
            var effortSummary = string.Join(" · ", bucket.Efforts.Take(3).Select(e =>
                bucket.Efforts.Count == 1 && bucket.SessionCount == 1
                    ? e.Label
                    : $"{e.Label} ×{e.Count}"));
            if (bucket.Efforts.Count > 3) effortSummary += $" +{bucket.Efforts.Count - 3}";
            details.Add((zh ? "强度分布" : "Effort", effortSummary, null));
        }

        if (bucket.Providers.Count > 0)
        {
            var providerSummary = string.Join(" · ", bucket.Providers.Take(3).Select(p =>
                bucket.Providers.Count == 1
                    ? ProviderDisplayName(p.ProviderId)
                    : $"{ProviderDisplayName(p.ProviderId)} ×{p.Count}"));
            details.Add((zh ? "所属工具" : "Tools", providerSummary, null));
        }

        if (bucket.TotalTokens > 0 || bucket.CacheHitPercent is not null)
        {
            string usageText;
            if (bucket.TotalTokens > 0 && bucket.CacheHitPercent is { } hit)
            {
                usageText = zh
                    ? $"{NativeText.FormatTokenCount(bucket.TotalTokens)} · 缓存 {NativeText.FormatCacheHitPercent(hit)}"
                    : $"{NativeText.FormatTokenCount(bucket.TotalTokens)} · cache {NativeText.FormatCacheHitPercent(hit)}";
            }
            else if (bucket.TotalTokens > 0)
            {
                usageText = NativeText.FormatTokenCount(bucket.TotalTokens);
            }
            else
            {
                usageText = zh
                    ? $"缓存 {NativeText.FormatCacheHitPercent(bucket.CacheHitPercent!.Value)}"
                    : $"Cache {NativeText.FormatCacheHitPercent(bucket.CacheHitPercent!.Value)}";
            }
            details.Add((zh ? "会话用量" : "Tokens", usageText, null));
        }

        var isSelected = _hasModelFilter && MatchesModelKey(bucket.Model, _selectedModelFilter);
        var footerHint = isSelected
            ? (zh ? "当前已筛选 · 再次点击取消筛选" : "Filtered · click again to clear")
            : (zh ? "点击按此模型筛选会话列表" : "Click to filter chats by this model");

        const float topPad = 7f;
        const float headerH = 16f;
        const float dividerGap = 6f;
        const float rowH = 17f;
        const float footerH = 15f;
        const float bottomPad = 6f;

        var maxCardW = Math.Max(160f, panel.Width - 16f);
        var headerW = 20f + 10f
            + (float)Math.Ceiling(graphics.MeasureString(modelName, _metricLabelFont).Width)
            + 10f
            + (float)Math.Ceiling(graphics.MeasureString(countShareText, _subtitleFont).Width);
        var desiredW = Math.Max(headerW, (float)Math.Ceiling(graphics.MeasureString(footerHint, _subtitleFont).Width) + 22f);
        foreach (var row in details)
        {
            var lw = (float)Math.Ceiling(graphics.MeasureString(row.Label, _subtitleFont).Width);
            var vw = (float)Math.Ceiling(graphics.MeasureString(row.Value, _subtitleFont).Width);
            desiredW = Math.Max(desiredW, 20f + lw + 12f + vw);
        }
        var cardW = Math.Clamp(desiredW, Math.Min(210f, maxCardW), maxCardW);
        var cardH = topPad + headerH + dividerGap + details.Count * rowH + footerH + bottomPad;

        var targetCenterX = target.X + target.Width / 2f;
        var cardX = Math.Clamp(targetCenterX - cardW / 2f, panel.X + 8f, panel.Right - 8f - cardW);
        var cardY = target.Bottom + 5f;
        var card = new RectangleF(cardX, cardY, cardW, cardH);
        _lastModelSummaryTooltipBounds = card;

        var smoothing = graphics.SmoothingMode;
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        using (var shadowPath = RoundedRectangle(new RectangleF(card.X, card.Y + 2f, card.Width, card.Height), 7f))
        using (var shadowBrush = new SolidBrush(Color.FromArgb(130, 0, 0, 0)))
            graphics.FillPath(shadowBrush, shadowPath);

        using var bgBrush = new SolidBrush(Color.FromArgb(255, 16, 18, 24));
        using var borderPen = new Pen(Color.FromArgb(145, accent), 1f);
        using (var cardPath = RoundedRectangle(card, 7f))
        {
            graphics.FillPath(bgBrush, cardPath);
            graphics.DrawPath(borderPen, cardPath);
        }

        var tipX = Math.Clamp(targetCenterX, card.X + 9f, card.Right - 9f);
        PointF[] fillTri = [new(tipX - 4f, card.Top + 0.6f), new(tipX + 4f, card.Top + 0.6f), new(tipX, card.Top - 3.6f)];
        graphics.FillPolygon(bgBrush, fillTri);
        graphics.DrawLine(borderPen, tipX - 4f, card.Top, tipX, card.Top - 3.6f);
        graphics.DrawLine(borderPen, tipX, card.Top - 3.6f, tipX + 4f, card.Top);

        using var heroBrush = new SolidBrush(GraphiteHeroText);
        using var primaryBrush = new SolidBrush(GraphitePrimaryText);
        using var mutedBrush = new SolidBrush(GraphiteSecondaryText);
        using var dimBrush = new SolidBrush(GraphiteMutedText);
        using var accentBrush = new SolidBrush(accent);
        using var dividerPen = new Pen(GraphiteDivider, 1f);
        using var trimmed = new StringFormat(StringFormatFlags.NoWrap)
        {
            Trimming = StringTrimming.EllipsisCharacter,
            LineAlignment = StringAlignment.Center,
        };

        var innerX = card.X + 10f;
        var innerW = card.Width - 20f;
        graphics.FillEllipse(accentBrush, innerX, card.Y + topPad + (headerH - 5f) / 2f, 5f, 5f);
        var countShareW = Math.Min(innerW * 0.48f, (float)Math.Ceiling(graphics.MeasureString(countShareText, _subtitleFont).Width) + 2f);
        var titleW = Math.Max(40f, innerW - 10f - countShareW - 6f);
        graphics.DrawString(modelName, _metricLabelFont, heroBrush,
            new RectangleF(innerX + 9f, card.Y + topPad, titleW, headerH), trimmed);
        UiPaint.Text(graphics, countShareText, _subtitleFont, accentBrush,
            new RectangleF(card.Right - 10f - countShareW, card.Y + topPad, countShareW, headerH), StringAlignment.Far);

        var divY = card.Y + topPad + headerH + 2.5f;
        graphics.DrawLine(dividerPen, innerX, divY, card.Right - 10f, divY);

        var y = card.Y + topPad + headerH + dividerGap;
        foreach (var row in details)
        {
            var labelW = Math.Min(innerW * 0.36f, (float)Math.Ceiling(graphics.MeasureString(row.Label, _subtitleFont).Width) + 4f);
            var valW = Math.Max(40f, innerW - labelW - 6f);
            UiPaint.Text(graphics, row.Label, _subtitleFont, mutedBrush,
                new RectangleF(innerX, y, labelW, rowH), StringAlignment.Near);
            if (row.ValueAccent is { } valColor)
            {
                using var valBrush = new SolidBrush(valColor);
                UiPaint.Text(graphics, row.Value, _subtitleFont, valBrush,
                    new RectangleF(card.Right - 10f - valW, y, valW, rowH), StringAlignment.Far);
            }
            else
            {
                UiPaint.Text(graphics, row.Value, _subtitleFont, primaryBrush,
                    new RectangleF(card.Right - 10f - valW, y, valW, rowH), StringAlignment.Far);
            }
            y += rowH;
        }

        UiPaint.Text(graphics, footerHint, _subtitleFont, dimBrush,
            new RectangleF(innerX, y + 1f, innerW, footerH), StringAlignment.Near);
        graphics.SmoothingMode = smoothing;
    }

    private static bool IsExternalProvider(string? providerId) =>
        providerId is { Length: > 0 }
        && !string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal);

    private static Color ProviderSessionAccent(string? providerId) =>
        IsExternalProvider(providerId) ? ProviderAccent(providerId!) : RecordedAccent;

    private static Image SessionLogo(string? providerId) => providerId switch
    {
        ExternalProviderTokenLedger.AntigravityProviderId => ProviderIcons.For(UsageProviderIds.Antigravity) ?? OpenAiLogo,
        ExternalProviderTokenLedger.GrokProviderId => ProviderIcons.For(UsageProviderIds.Grok) ?? OpenAiLogo,
        ExternalProviderTokenLedger.ClaudeProviderId => ProviderIcons.For(UsageProviderIds.Claude) ?? OpenAiLogo,
        _ => OpenAiLogo,
    };

    private static Color InstanceRingColor(double? remaining) => GlassDockLayout.Band(remaining) switch
    {
        "red" => Color.FromArgb(224, 122, 140),
        "amber" => Color.FromArgb(229, 162, 60),
        "green" => Color.FromArgb(61, 198, 150),
        _ => RecordedAccent,
    };

    private void DrawInstanceRing(Graphics graphics, RectangleF bounds, double? remaining, Color ringColor, string? providerId)
    {
        const float stroke = 1.4f;
        var core = RectangleF.Inflate(bounds, -stroke - .2f, -stroke - .2f);
        var pixels = Math.Max(8, (int)MathF.Round(core.Width * UiScale));
        var baked = GlassDockPainter.BakedIcon(SessionLogo(providerId), pixels, .3f * UiScale, .92f);
        var interpolation = graphics.InterpolationMode;
        graphics.InterpolationMode = InterpolationMode.HighQualityBilinear;
        graphics.DrawImage(baked, core);
        graphics.InterpolationMode = interpolation;

        var ellipse = RectangleF.Inflate(bounds, -stroke / 2, -stroke / 2);
        using (var track = new Pen(Color.FromArgb(52, 255, 255, 255), stroke))
            graphics.DrawEllipse(track, ellipse);
        var sweep = remaining is null ? 360f : GlassDockLayout.RingSweep(remaining);
        if (sweep > 0)
        {
            using var arc = new Pen(ringColor, stroke) { StartCap = LineCap.Round, EndCap = LineCap.Round };
            if (sweep >= 360f) graphics.DrawEllipse(arc, ellipse);
            else graphics.DrawArc(arc, ellipse, GlassDockLayout.RingStart(remaining), sweep);
        }
    }
}
