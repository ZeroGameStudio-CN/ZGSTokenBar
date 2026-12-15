using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

/// <summary>Quota-window section: remaining, pace, reset, plan/account, credits and reset cards.</summary>
internal sealed partial class QuotaPopoverForm
{
    /// <summary>
    /// Shared layout. A missing metric consumes no space. Recorded zeroes remain visible.
    /// </summary>
    private void DrawQuotaCard(Graphics graphics, RectangleF body, QuotaPopoverContent content)
    {
        var used = content.Window.UsedPercent is null
            ? (double?)null
            : Math.Clamp(content.Window.UsedPercent.Value, 0, 100);
        var remaining = used is null ? (double?)null : 100 - used.Value;
        var now = _renderNow ?? DateTimeOffset.UtcNow;
        var blocked = content.WeeklyBlockResetAt is not null;
        var valueColor = blocked || remaining is null ? CardDim : QuotaColorScale.ForRemaining(remaining.Value);
        var left = body.X + 14;
        var right = body.Right - 14;
        var y = body.Y;
        using var titleBrush = new SolidBrush(CardTitle);
        using var valueBrush = new SolidBrush(CardValue);
        using var mutedBrush = new SolidBrush(CardMuted);
        using var dimBrush = new SolidBrush(Color.FromArgb(133, 145, 165));
        using var tealBrush = new SolidBrush(CardTeal);
        using var hairline = new Pen(CardHairline, 1f);

        _windowChipBounds = RectangleF.Empty;
        _windowRowTargets.Clear();
        var canSwitchWindow = CanSwitchRingWindow(content);
        var hasStarredDetails = DetailWindows(content.Card).Any(w => w.Label.StartsWith("★ ", StringComparison.Ordinal));

        // Header.
        DrawLogo(graphics, _providerLogo!, new RectangleF(left, y + 13, 28, 28));
        var window = QuotaDisplayFormatting.FormatWindowShort(content.Window);
        var chipText = content.HasProviderRingOverride ? $"★ {window}" : window;
        var chipWidth = graphics.MeasureString(chipText, _cardChipFont, PointF.Empty, StringFormat.GenericTypographic).Width + 12;
        var chip = new RectangleF(right - chipWidth, y + 14, chipWidth, 16);
        if (canSwitchWindow) _windowChipBounds = chip;
        using (var chipPath = RoundedRectangle(chip, 8))
        using (var chipFill = new SolidBrush(_windowChipHovered
            ? Color.FromArgb(36, 129, 140, 248)
            : content.HasProviderRingOverride ? Color.FromArgb(24, 129, 140, 248) : Color.FromArgb(14, 255, 255, 255)))
        using (var chipEdge = new Pen(_windowChipHovered
            ? Color.FromArgb(165, 129, 140, 248)
            : content.HasProviderRingOverride ? Color.FromArgb(115, 129, 140, 248) : Color.FromArgb(40, 255, 255, 255), 1f))
        {
            graphics.FillPath(chipFill, chipPath);
            graphics.DrawPath(chipEdge, chipPath);
        }
        UiPaint.Text(graphics, chipText, _cardChipFont, _windowChipHovered || content.HasProviderRingOverride ? valueBrush : mutedBrush, chip, StringAlignment.Center);
        var titleRight = chip.X - 6;
        if (content.Pinned)
        {
            UiIcons.Pin(graphics, new RectangleF(chip.X - 17, y + 16, 12, 12), UiPalette.Slate400);
            titleRight -= 16;
        }
        UiPaint.Text(graphics, content.Card.Label, _cardTitleFont, titleBrush,
            new RectangleF(left + 38, y + 12, Math.Max(1, titleRight - left - 38), 18), StringAlignment.Near);
        DrawPlanAndAccount(graphics, content.Card, new RectangleF(left + 38, y + 31, right - left - 38, 14));

        // Hero: remaining % on the left, reset countdown on the right.
        var percent = remaining is null ? "--" : FormatPercent(remaining.Value);
        using var heroBrush = new SolidBrush(valueColor);
        UiPaint.Text(graphics, percent, _cardHeroFont, heroBrush, new RectangleF(left - 1, y + 50, 110, 32), StringAlignment.Near);
        var heroWidth = graphics.MeasureString(percent, _cardHeroFont, PointF.Empty, StringFormat.GenericTypographic).Width;
        UiPaint.Text(graphics, _text.IsChinese ? "剩余" : "left", _cardRowFont, mutedBrush,
            new RectangleF(left + heroWidth + 7, y + 63, 32, 14), StringAlignment.Near);
        var countdown = blocked
            ? _text.FormatResetCountdown(content.WeeklyBlockResetAt!.Value, now)
            : content.Window.ResetsAt is { } reset ? _text.FormatResetCountdown(reset, now) : "—";
        UiPaint.Text(graphics, countdown, _cardRowStrongFont, blocked || content.Window.ResetsAt is null ? dimBrush : valueBrush,
            new RectangleF(right - 120, y + 54, 120, 15), StringAlignment.Far);
        var resetText = content.Card.CodexImport switch
        {
            CodexImportState.CockpitSignInRequired => _text.IsChinese ? "请在 Cockpit 更新登录" : "Sign in again in Cockpit",
            CodexImportState.SignInRequired => _text.IsChinese ? "登录已失效，请重新导入" : "Sign in and reimport",
            _ when blocked => _text.WeeklyQuotaBlocked,
            _ => content.Window.ResetsAt is { } resetAt ? _text.ResetAt(resetAt, now) : _text.ResetUnavailable,
        };
        UiPaint.Text(graphics, resetText, _cardSmallFont, mutedBrush,
            new RectangleF(right - 140, y + 70, 140, 12), StringAlignment.Far);

        // Progress rail.
        // The rail fills to the figure shown (floored like the hero %), and a small diamond marks
        // where remaining would be now if the window were used evenly (100 − elapsed share).
        var rail = new RectangleF(left, y + 88, right - left, 6);
        UiPaint.ProgressBar(graphics, rail, remaining is { } shown ? PercentFormat.RemainingValue(shown) / 100 : null,
            valueColor, Color.White.WithAlpha(18), minFill: 6);
        if (!blocked && remaining is not null && QuotaDisplayFormatting.ExpectedRemaining(content.Window, now) is { } expected)
            UiPaint.PaceMarker(graphics, rail, expected / 100);
        if (content.PreviousReset is { } reading)
        {
            var history = _text.PreviousReset(reading);
            UiIcons.Clock(graphics, new RectangleF(left, y + 101, 10, 10), CardMuted);
            UiPaint.Text(graphics, history.Label, _cardSmallFont, mutedBrush,
                new RectangleF(left + 16, y + 99, 72, 14), StringAlignment.Near);
            UiPaint.Text(graphics, history.Value, _cardRowStrongFont, valueBrush,
                new RectangleF(left + 87, y + 98, 39, 16), StringAlignment.Near);
            UiPaint.Text(graphics, history.Time, _cardSmallFont, mutedBrush,
                new RectangleF(right - 86, y + 99, 86, 14), StringAlignment.Far);
            y += ResetHistoryHeight;
        }
        var rowY = y + 112;
        if (content.Pace is not null || HasTokenNote(content))
            graphics.DrawLine(hairline, left, y + 104.5f, right, y + 104.5f);
        if (content.Pace is { } estimate)
        {
            var pace = _text.QuotaPace(estimate, now, content.Window.ResetsAt);
            var hasPace = pace.Right.Length > 0;
            UiIcons.Trend(graphics, new RectangleF(left, rowY + 3, 10, 10), hasPace ? CardTeal : CardMuted);
            UiPaint.Text(graphics, pace.Left, _cardRowFont, hasPace ? tealBrush : mutedBrush,
                new RectangleF(left + 16, rowY, hasPace ? 110 : right - left - 16, 16), StringAlignment.Near);
            if (hasPace)
                UiPaint.Text(graphics, pace.Right, _cardRowStrongFont, tealBrush,
                    new RectangleF(right - 96, rowY, 96, 16), StringAlignment.Far);
            rowY += MetricRowHeight;
        }
        if (HasTokenNote(content) && QuotaTokenUsage is { } tokens)
        {
            UiIcons.Tokens(graphics, new RectangleF(left, rowY + 3, 10, 10), CardValue);
            UiPaint.Text(graphics, tokens.Label, _cardRowFont, mutedBrush,
                new RectangleF(left + 16, rowY, 120, 16), StringAlignment.Near);
            UiPaint.Text(graphics, tokens.Value, _cardRowStrongFont, valueBrush,
                new RectangleF(right - 96, rowY, 96, 16), StringAlignment.Far);
            UiPaint.Text(graphics, tokens.Detail, _cardSmallFont, dimBrush,
                new RectangleF(left + 16, rowY + 17, right - left - 16, 12), StringAlignment.Near);
        }

        // Keep all switchable windows, including the selected window, as hit targets.
        rowY = y + 166 - MissingMetricHeight(content);
        if (DetailRowCount(content) > 0) graphics.DrawLine(hairline, left, rowY + .5f, right, rowY + .5f);
        rowY += DetailSectionPadding / 2f;
        foreach (var detail in DetailWindows(content.Card))
        {
            var detailUsed = detail.UsedPercent is { } value ? Math.Clamp(value, 0, 100) : (double?)null;
            var detailRemaining = detailUsed is null ? (double?)null : 100 - detailUsed.Value;
            var current = string.Equals(detail.Label, content.Window.Label, StringComparison.Ordinal)
                && detail.Duration == content.Window.Duration;
            var tone = detailRemaining is null ? CardDim : QuotaColorScale.ForRemaining(detailRemaining.Value);
            var rowKind = canSwitchWindow && detail.UsedPercent is not null ? DockRingWindowPolicy.Classify(detail) : null;
            var rowSwitchable = rowKind is DockRingWindowPolicy.FiveHour or DockRingWindowPolicy.SevenDay
                && (!hasStarredDetails || detail.Label.StartsWith("★ ", StringComparison.Ordinal));
            var rowBounds = new RectangleF(left - 2, rowY, right - left + 4, DetailRowHeight);
            if (rowSwitchable)
            {
                var targetIndex = _windowRowTargets.Count;
                _windowRowTargets.Add((rowBounds, rowKind!));
                if (targetIndex == _hoveredWindowRowIndex)
                {
                    using var hoverPath = RoundedRectangle(rowBounds, 4f);
                    using var hoverFill = new SolidBrush(Color.FromArgb(24, 255, 255, 255));
                    graphics.FillPath(hoverFill, hoverPath);
                }
            }
            using (var dot = new SolidBrush(current ? tone : Color.FromArgb(120, tone)))
                graphics.FillEllipse(dot, left + 1, rowY + 6, 6, 6);
            UiPaint.Text(graphics, DetailWindowLabel(detail), _cardRowFont, current ? valueBrush : mutedBrush,
                new RectangleF(left + 13, rowY, 100, DetailRowHeight), StringAlignment.Near);
            UiPaint.Text(graphics, detail.ResetsAt is { } at ? CompactResetTime(at, now) : "—", _cardSmallFont, dimBrush,
                new RectangleF(right - 140, rowY + 1, 96, DetailRowHeight), StringAlignment.Far);
            using (var percentBrush = new SolidBrush(detailRemaining is null ? CardDim : tone))
                UiPaint.Text(graphics, detailRemaining is null ? "—" : current && remaining == detailRemaining
                        ? (_text.IsChinese ? "当前" : "Current") : FormatPercent(detailRemaining.Value),
                    current ? _cardSmallFont : _cardRowStrongFont, percentBrush,
                    new RectangleF(right - 42, rowY, 42, DetailRowHeight), StringAlignment.Far);
            rowY += DetailRowHeight;
        }
        if (content.Card.Provider == ProviderKind.Codex && content.Card.Credits is { } credits)
        {
            UiIcons.Credits(graphics, new RectangleF(left, rowY + 4, 10, 10), credits.HasCredits || credits.Unlimited ? CardValue : CardMuted);
            UiPaint.Text(graphics, _text.IsChinese ? "积分" : "Credits", _cardRowFont, mutedBrush,
                new RectangleF(left + 16, rowY, 90, DetailRowHeight), StringAlignment.Near);
            UiPaint.Text(graphics, CreditsText(credits, _text.IsChinese), _cardRowStrongFont,
                credits.HasCredits || credits.Unlimited ? valueBrush : dimBrush,
                new RectangleF(right - 120, rowY, 120, DetailRowHeight), StringAlignment.Far);
            rowY += DetailRowHeight;
        }
        if (content.Card.Provider == ProviderKind.Codex && content.ResetCards is { } cards)
        {
            var hasCards = cards.Count > 0;
            UiIcons.ResetCard(graphics, new RectangleF(left, rowY + 4, 10, 10), hasCards ? CardTeal : CardMuted);
            UiPaint.Text(graphics, _text.IsChinese ? "重置卡" : "Reset cards", _cardRowFont, mutedBrush,
                new RectangleF(left + 16, rowY, 90, DetailRowHeight), StringAlignment.Near);
            UiPaint.Text(graphics, ResetCardsText(cards, now, _text.IsChinese), _cardRowStrongFont,
                hasCards ? valueBrush : dimBrush,
                new RectangleF(right - 160, rowY, 160, DetailRowHeight), StringAlignment.Far);
            rowY += DetailRowHeight;
        }
        if (content.Card.Subscription?.End is not null)
        {
            var (label, value) = SubscriptionText(content.Card.Subscription, now, _text.IsChinese);
            UiIcons.Calendar(graphics, new RectangleF(left, rowY + 4, 10, 10), value is null ? CardMuted : CardValue);
            UiPaint.Text(graphics, label, _cardRowFont, mutedBrush,
                new RectangleF(left + 16, rowY, 90, DetailRowHeight), StringAlignment.Near);
            UiPaint.Text(graphics, value ?? "—", _cardRowStrongFont,
                value is null ? dimBrush : valueBrush,
                new RectangleF(right - 140, rowY, 140, DetailRowHeight), StringAlignment.Far);
        }
        var footerY = body.Y + (UnifiedBodyHeight(content) - LogicalUnifiedQuotaBodyHeight);
        if (content.CanOpenCodexStrategy)
        {
            _strategyButtonBounds = new RectangleF(left, footerY + 166.5f - StrategyActionRowHeight, right - left, StrategyActionRowHeight - 5f);
            using var pillPath = RoundedRectangle(_strategyButtonBounds, 6f);
            using var pillFill = new SolidBrush(_strategyButtonHovered ? Color.FromArgb(34, 147, 197, 253) : Color.FromArgb(16, 255, 255, 255));
            using var pillEdge = new Pen(_strategyButtonHovered ? Color.FromArgb(110, 147, 197, 253) : Color.FromArgb(38, 255, 255, 255), 1f);
            using var pillInk = new SolidBrush(Color.FromArgb(_strategyButtonHovered ? 255 : 225, 147, 197, 253));
            graphics.FillPath(pillFill, pillPath);
            graphics.DrawPath(pillEdge, pillPath);
            var label = _text.IsChinese ? "查看 Codex 使用策略 ›" : "Codex usage strategy ›";
            UiPaint.Text(graphics, label, _cardSmallFont, pillInk, _strategyButtonBounds, StringAlignment.Center);
        }
        else
        {
            _strategyButtonBounds = RectangleF.Empty;
        }

        // Footer.
        graphics.DrawLine(hairline, left, footerY + 166.5f, right, footerY + 166.5f);
        UiPaint.Text(graphics, _text.Freshness(content.CapturedAt, now), _cardSmallFont, mutedBrush,
            new RectangleF(left, footerY + 170, 110, 12), StringAlignment.Near);
        UiPaint.Text(graphics, content.Pinned ? _text.ClosePinnedHint : _text.PinHint, _cardSmallFont, mutedBrush,
            new RectangleF(right - 110, footerY + 170, 110, 12), StringAlignment.Far);
    }

    private static bool CanSwitchRingWindow(QuotaPopoverContent content)
    {
        if (content.Card.IsService || string.IsNullOrWhiteSpace(content.RingProviderId)) return false;
        var usable = content.Card.Windows.Where(w => w.UsedPercent is not null).ToArray();
        if (usable.Length < 2) return false;
        var hasStarred = usable.Any(w => w.Label.StartsWith("★ ", StringComparison.Ordinal));
        var scoped = hasStarred
            ? usable.Where(w => w.Label.StartsWith("★ ", StringComparison.Ordinal))
            : usable;
        var has5h = false;
        var has7d = false;
        foreach (var w in scoped)
        {
            var kind = DockRingWindowPolicy.Classify(w);
            if (kind == DockRingWindowPolicy.FiveHour) has5h = true;
            else if (kind == DockRingWindowPolicy.SevenDay) has7d = true;
        }
        return has5h && has7d;
    }

    /// <summary>"Gemini · 7d" stays as the provider named it; plain windows use the short chip text (5h / 7d).</summary>
    internal static string DetailWindowLabel(QuotaWindow window) =>
        window.Label.Contains(" · ", StringComparison.Ordinal) ? window.Label : QuotaDisplayFormatting.FormatWindowShort(window);

    /// <summary>Local reset time: "HH:mm" inside a day, "M/d HH:mm" beyond.</summary>
    internal static string CompactResetTime(DateTimeOffset reset, DateTimeOffset now)
    {
        var local = reset.ToLocalTime();
        var format = reset - now < TimeSpan.FromHours(20) ? "HH:mm" : "M/d HH:mm";
        return local.ToString(format, System.Globalization.CultureInfo.InvariantCulture);
    }

    internal static string CreditsText(CodexCreditBalance credits, bool chinese)
    {
        if (credits.Unlimited) return chinese ? "无限" : "Unlimited";
        if (credits.Balance is { } balance)
        {
            var amount = balance.ToString(balance >= 1000 ? "N0" : "0.##", System.Globalization.CultureInfo.InvariantCulture);
            return chinese ? $"剩余 {amount}" : $"{amount} left";
        }
        return credits.HasCredits ? (chinese ? "有积分" : "Available") : (chinese ? "无" : "None");
    }

    /// <summary>Label and value of the subscription row; value is null when the source has no dates.</summary>
    /// <summary>"2 张 · 11/20 到期" / "2 cards · exp 11/20"; "0 张" when the account has none.</summary>
    internal static string ResetCardsText(CodexResetCards cards, DateTimeOffset now, bool chinese)
    {
        var count = chinese ? $"{cards.Count} 张" : $"{cards.Count} card{(cards.Count == 1 ? "" : "s")}";
        if (cards.Count <= 0 || cards.NextExpiry is not { } expiry || expiry <= now) return count;
        var local = expiry.ToLocalTime().ToString("M/d", System.Globalization.CultureInfo.InvariantCulture);
        return chinese ? $"{count} · {local} 到期" : $"{count} · exp {local}";
    }

    internal static (string Label, string? Value) SubscriptionText(UsageSubscriptionPeriod? period, DateTimeOffset now, bool chinese)
    {
        var culture = System.Globalization.CultureInfo.InvariantCulture;
        string Days(DateTimeOffset end)
        {
            var days = (int)Math.Ceiling((end - now).TotalDays);
            return days <= 0 ? (chinese ? "今天" : "today") : chinese ? $"剩{days}天" : $"{days}d";
        }
        switch (period)
        {
            case { Kind: "active-until", End: { } until }:
                return (chinese ? "订阅有效期" : "Subscription",
                    (chinese ? "至 " : "until ") + until.ToLocalTime().ToString("yyyy/M/d", culture) + " · " + Days(until));
            case { Kind: "quota-reset", End: { } reset }:
                return (chinese ? "额度周期" : "Allowance",
                    (chinese ? "重置 " : "resets ") + reset.ToLocalTime().ToString("M/d", culture) + " · " + Days(reset));
            case { End: { } end }:
                var start = period.Start is { } from ? from.ToLocalTime().ToString("M/d", culture) + "–" : "";
                return (chinese ? "计费周期" : "Billing period",
                    start + end.ToLocalTime().ToString("M/d", culture) + " · " + (chinese ? "续费" : "renews ") + Days(end));
            default:
                return (chinese ? "订阅" : "Subscription", null);
        }
    }

    /// <summary>Plan pill (any provider) followed by the account hint.</summary>
    private void DrawPlanAndAccount(Graphics graphics, QuotaCard card, RectangleF bounds)
    {
        var plan = CardPlanLabel(card);
        var x = bounds.X;
        if (plan is not null)
        {
            var style = PlanBadgePresentation.TryGetStyle(plan, out var known)
                ? known
                : new PlanBadgeStyle(Color.FromArgb(34, 38, 50), Color.FromArgb(70, 78, 98), Color.FromArgb(214, 220, 232));
            var width = graphics.MeasureString(plan, _statusFont, PointF.Empty, StringFormat.GenericTypographic).Width + 10;
            var pill = new RectangleF(x, bounds.Y, width, 13);
            using var path = RoundedRectangle(pill, 4);
            using var fill = new SolidBrush(style.Fill);
            using var edge = new Pen(style.Border, 1);
            using var ink = new SolidBrush(style.Text);
            graphics.FillPath(fill, path);
            graphics.DrawPath(edge, path);
            UiPaint.Text(graphics, plan, _statusFont, ink, pill, StringAlignment.Center);
            x = pill.Right + 6;
        }
        var account = HasAccountHint(card) ? card.AccountHint! : plan is null ? _text.LiveQuota : null;
        if (account is null) return;
        using var brush = new SolidBrush(Color.FromArgb(190, 198, 212));
        UiPaint.Text(graphics, account, _subtitleFont, brush,
            new RectangleF(x, bounds.Y, Math.Max(1, bounds.Right - x), bounds.Height), StringAlignment.Near);
    }

    /// <summary>Plan label for the header pill: shared Codex labels, otherwise the provider's own plan name.</summary>
    internal static string? CardPlanLabel(QuotaCard card)
    {
        if (string.IsNullOrWhiteSpace(card.Badge)) return null;
        if (card.Provider == ProviderKind.Codex) return PlanBadgePresentation.Label(card.Badge);
        var label = card.Badge.Trim().ToUpperInvariant();
        // A sign-in type is not a plan; older snapshots stored Grok's auth_mode here.
        if (SignInTypes.Contains(label)) return null;
        return label.Length > 18 ? label[..18].TrimEnd() : label;
    }

    private static readonly HashSet<string> SignInTypes = new(StringComparer.Ordinal)
    {
        "OIDC", "OAUTH", "OAUTH2", "API_KEY", "APIKEY", "API KEY", "SSO", "DEVICE", "BROWSER", "TOKEN",
    };

}
