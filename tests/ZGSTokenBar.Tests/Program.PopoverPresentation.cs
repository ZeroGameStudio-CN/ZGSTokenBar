using System.Drawing;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void TestNativeLocalization()
    {
        var zh = NativeText.For("zh-CN");
        var en = NativeText.For("en");
        var health = new ProviderHealth(
            ProviderKind.Codex,
            false,
            "legacy detail must not leak",
            ProviderHealthCode.MissingCredentials);
        var now = DateTimeOffset.Parse("2026-07-28T16:00:00+08:00");

        Equal("zh-CN", zh.Locale, "Chinese locale");
        Equal("en", en.Locale, "English locale");
        Equal("设置", zh.Settings, "Chinese settings");
        Equal("Settings", en.Settings, "English settings");
        Equal("点击固定", zh.CodexTokenPopoverSubtitle(false), "Chinese token preview subtitle");
        Equal("PINNED", en.CodexTokenPopoverSubtitle(true), "English token pinned subtitle");
        Equal("受周额度限制", zh.WeeklyQuotaBlocked, "Chinese weekly quota block");
        Equal("blocked by weekly limit", en.WeeklyQuotaBlocked, "English weekly quota block");
        Equal("未找到 Codex OAuth 凭据。", zh.Health(health, now), "semantic Chinese health");
        Equal("Codex OAuth credentials were not found.", en.Health(health, now), "semantic English health");
        Equal("😀…", NativeText.TruncateTextElements("😀中文", 3), "surrogate-safe truncation");

        var previous = new AppSettings { Locale = "zh-CN" };
        var localeOnly = new AppSettings { Locale = "en" };
        var localeAndRefresh = new AppSettings { Locale = "en", RefreshMinutes = 10 };
        Equal(true, QuotaApplicationContext.IsLocaleOnlyChange(previous, localeOnly), "locale-only save avoids refresh");
        Equal(false, QuotaApplicationContext.IsLocaleOnlyChange(previous, localeAndRefresh), "other settings still refresh");
    }

    static void TestQuotaPacePopoverPresentation()
    {
        var zh = NativeText.For("zh-CN");
        var en = NativeText.For("en");
        var now = DateTimeOffset.Parse("2026-07-31T18:00:00+08:00");
        var projected = new QuotaPaceEstimate(
            QuotaPaceStatus.ProjectedExhaustion,
            new QuotaCyclePace(
                60,
                10,
                23.333,
                now.AddHours(1).AddMinutes(17),
                false,
                .643),
            new QuotaRecentTrend(
                TimeSpan.FromHours(1),
                8.4,
                now.AddHours(8).AddMinutes(27),
                false,
                QuotaTrendConfidence.Stable),
            TimeSpan.FromHours(1),
            now.AddMinutes(15));

        var capacity = new CodexQuotaTokenSummary(
            "codex.capacity",
            "7d",
            TimeSpan.FromDays(7).Ticks,
            12_400_000,
            15_800_000,
            13_100_000,
            3,
            true,
            3_596_000,
            29,
            true,
            RecentWeeklyAverageTokens: 5_000_000_000);
        Equal(
            ("满额 Token 估算", "≈12.4M", "已用 3.60M Token · 样本 29%"),
            zh.CodexQuotaTokenUsage(capacity)!.Value,
            "100 percent capacity and its recorded cycle sample share one section");
        var screenshotRegression = capacity with
        {
            CurrentCapacityTokens = 4_311_063_479,
            MaxCapacityTokens = null,
            AverageCapacityTokens = null,
            CompletedCycleCount = 0,
            CurrentObservedTokens = 1_638_204_122,
            CurrentObservedSpanPercent = 38,
            CoversCycleStart = false,
        };
        Equal(
            ("满额 Token 估算", "≈4.31B", "部分记录 1.64B Token · 样本 38%"),
            zh.CodexQuotaTokenUsage(screenshotRegression)!.Value,
            "partial cycle distinguishes recorded usage from extrapolated full-quota capacity");
        Equal(
            ("100% estimate", "≈4.31B", "Partial 1.64B tokens · 38% sample"),
            en.CodexQuotaTokenUsage(screenshotRegression)!.Value,
            "English capacity estimate retains its partial sample");
        var localFallback = screenshotRegression with
        {
            CurrentCapacityTokens = 1_575_299_235,
            CurrentObservedTokens = 976_685_526,
            CurrentObservedSpanPercent = 62,
            CoversCycleStart = true,
            IsCurrentLocalFallback = true,
        };
        Equal(
            ("满额 Token 估算", "≈1.58B", "本机 977M Token · 样本 62%"),
            zh.CodexQuotaTokenUsage(localFallback)!.Value,
            "local capacity estimate retains its device-scoped sample");
        Equal(
            ("100% estimate", "≈1.58B", "Local 977M tokens · 62% sample"),
            en.CodexQuotaTokenUsage(localFallback with { CoversCycleStart = false })!.Value,
            "English local estimate identifies the observed source");
        Equal(
            ("已记录 Token", "1.64B", "本周期部分用量"),
            zh.CodexQuotaTokenUsage(screenshotRegression with { CurrentCapacityTokens = null })!.Value,
            "recorded usage remains available when capacity cannot be estimated");
        Equal<(string, string, string)?>(null, zh.CodexQuotaTokenUsage(null), "absent observations hide the unused token section");
        Equal<(string, string, string)?>(null, zh.CodexQuotaTokenUsage(capacity with { CurrentObservedTokens = null }),
            "historical capacity alone does not stand in for current usage");
        Equal("0", zh.CodexQuotaTokenUsage(capacity with { CurrentObservedTokens = 0 })!.Value.Value,
            "a measured zero remains distinct from missing observations");
        var thresholdTracker = new CodexQuotaTokenTracker();
        var thresholdReset = now.AddDays(4);
        thresholdTracker.Observe(TokenObservation("codex.threshold", "7d", TimeSpan.FromDays(7),
            now.AddMinutes(-2), 0, thresholdReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 1_000_000), now);
        thresholdTracker.Observe(TokenObservation("codex.threshold", "7d", TimeSpan.FromDays(7),
            now.AddMinutes(-1), .5, thresholdReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 1_500_000), now);
        Equal(
            ("已用 Token", "500K", "样本不足1%，待估算"),
            zh.CodexQuotaTokenUsage(thresholdTracker.GetSummary("codex.threshold", "7d", TimeSpan.FromDays(7).Ticks))!.Value,
            "sub-one-percent observations retain usage while explaining the pending estimate");
        thresholdTracker.Observe(TokenObservation("codex.threshold", "7d", TimeSpan.FromDays(7),
            now, 1, thresholdReset, CodexQuotaTokenTracker.ProfileLifetimeSourceKey, 2_000_000), now);
        Equal(
            ("满额 Token 估算", "≈100M", "已用 1.00M Token · 样本 1%"),
            zh.CodexQuotaTokenUsage(thresholdTracker.GetSummary("codex.threshold", "7d", TimeSpan.FromDays(7).Ticks))!.Value,
            "one observed percentage point produces the full-quota estimate from token deltas");
        using (var logo = new Bitmap(24, 24))
        using (var clock = new Bitmap(10, 10))
        using (var popover = new QuotaPopoverForm())
        {
            var card = PaceCard("codex.usage", "Codex", 29, now.AddDays(4), now);
            var content = new QuotaPopoverContent(card, card.Windows[0], null, now, projected, false);
            var history = content with { PreviousReset = new(0, now.AddHours(-1)) };
            Equal(18, QuotaPopoverForm.UnifiedBodyHeight(history) - QuotaPopoverForm.UnifiedBodyHeight(content),
                "a recorded zero gets one history row, missing history takes no space");
            Equal("0%", zh.PreviousReset(history.PreviousReset!).Value, "explicit zero before reset");
            Equal("<1%", en.PreviousReset(new(.6, now)).Value, "sub-percent remainder before reset");
            Equal("4天后", zh.FormatResetCountdown(now.AddDays(4), now), "omit zero hours from reset countdown");
            Equal("in 3h", en.FormatResetCountdown(now.AddHours(3), now), "omit zero minutes from reset countdown");
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                using var missing = popover.RenderForTest(content, zh, logo, clock, dpi, now);
                using var observed = popover.RenderForTest(content with { CodexQuotaTokens = capacity }, en, logo, clock, dpi, now);
                var unified = new Size(240 * dpi / 96, (QuotaPopoverForm.UnifiedBodyHeight(content) + 8) * dpi / 96);
                var withNote = new Size(240 * dpi / 96, (QuotaPopoverForm.UnifiedBodyHeight(content with { CodexQuotaTokens = capacity }) + 8) * dpi / 96);
                Equal(unified, missing.Size,
                    $"{dpi} DPI quota without observations keeps the shared card geometry");
                Equal(withNote, observed.Size,
                    $"{dpi} DPI observed usage adds the token row and its note");
            }
            Equal(QuotaPopoverForm.MetricRowHeight, QuotaPopoverForm.UnifiedBodyHeight(content)
                - QuotaPopoverForm.UnifiedBodyHeight(content with { Pace = null }), "No placeholder row when pace is missing");
            Equal(QuotaPopoverForm.UnifiedBodyHeight(content with { CodexQuotaTokens = capacity }),
                QuotaPopoverForm.UnifiedBodyHeight(content with { CodexQuotaTokens = capacity with { CurrentObservedTokens = 0 } }),
                "An observed zero still occupies its row");
            Check(!QuotaPopoverForm.HasTokenNote(content), "no token observation means no note under the token row");
            Check(QuotaPopoverForm.HasTokenNote(content with { CodexQuotaTokens = capacity }), "a Codex token observation carries its note");
            Equal(QuotaPopoverForm.MetricRowHeight + QuotaPopoverForm.TokenNoteHeight,
                QuotaPopoverForm.UnifiedBodyHeight(content with { CodexQuotaTokens = capacity }) - QuotaPopoverForm.UnifiedBodyHeight(content),
                "a missing Token observation removes the metric and its note");
        }
        var paceWindow = new QuotaWindow("7d", 40, now.AddDays(3.5), TimeSpan.FromDays(7));
        Equal(50d, Math.Round(QuotaDisplayFormatting.ExpectedRemaining(paceWindow, now)!.Value, 6),
            "half-way through a 7d window, even usage leaves 50% remaining");
        Equal(100d, QuotaDisplayFormatting.ExpectedRemaining(paceWindow with { ResetsAt = now.AddDays(8) }, now)!.Value,
            "before the window starts the expected remaining stays at 100%");
        Equal<double?>(null, QuotaDisplayFormatting.ExpectedRemaining(paceWindow with { ResetsAt = null }, now),
            "no reset time means no expected-usage marker");
        Equal<double?>(null, QuotaDisplayFormatting.ExpectedRemaining(paceWindow with { ResetsAt = now.AddMinutes(-1) }, now),
            "a passed reset hides the marker until the next window is read");
        Equal<double?>(null, QuotaDisplayFormatting.ExpectedRemaining(paceWindow with { Duration = TimeSpan.Zero }, now),
            "a window without a duration has no pace marker");
        Equal(79d, PercentFormat.RemainingValue(79.97), "the rail fills to the floored figure the hover shows");
        using (var tickBitmap = new Bitmap(40, 40))
        using (var tickGraphics = Graphics.FromImage(tickBitmap))
        {
            tickGraphics.Clear(Color.FromArgb(251, 191, 36));
            tickGraphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            // 75% expected remaining is 25% expected used, at 3 o'clock (consumption clockwise from 12).
            GlassDockPainter.DrawPaceTick(tickGraphics, new RectangleF(5, 5, 30, 30), 3.2f, 75);
            var tick = tickBitmap.GetPixel(35, 20);
            Check(tick.R > 230 && tick.G > 230 && tick.B > 230, $"pace tick reads near-white on an amber ring ({tick})");
            var outerTip = tickBitmap.GetPixel(37, 20);
            Check(outerTip.R > 230 && outerTip.G > 220 && outerTip.B > 200, $"pace tick protrudes visibly past the ring stroke ({outerTip})");
            var dark = tickBitmap.GetPixel(35, 21);
            Check(dark.GetBrightness() < Color.FromArgb(251, 191, 36).GetBrightness(), $"pace tick carries a dark outline ({dark})");
            var away = tickBitmap.GetPixel(5, 20);
            Equal(Color.FromArgb(251, 191, 36).ToArgb(), away.ToArgb(), "the tick is drawn only at the expected position");
        }
        using (var markerBitmap = new Bitmap(120, 30))
        using (var markerGraphics = Graphics.FromImage(markerBitmap))
        {
            var railGreen = Color.FromArgb(70, 229, 154);
            markerGraphics.Clear(railGreen);
            markerGraphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            UiPaint.PaceMarker(markerGraphics, new RectangleF(10, 12, 100, 6), 0.5);
            var center = markerBitmap.GetPixel(60, 15);
            Check(center.R > 230 && center.G > 200 && center.B < 180,
                $"pace marker center reads warm amber ({center})");
            var topProtrusion = markerBitmap.GetPixel(60, 10);
            Check(topProtrusion.R > 230 && topProtrusion.G > 200 && topProtrusion.B < 180,
                $"pace marker protrudes visibly above the rail ({topProtrusion})");
            var outlineBrightness = Math.Min(markerBitmap.GetPixel(61, 15).GetBrightness(), markerBitmap.GetPixel(62, 15).GetBrightness());
            Check(outlineBrightness < railGreen.GetBrightness(),
                $"pace marker carries a dark outline against the green rail ({outlineBrightness})");
            var untouched = markerBitmap.GetPixel(25, 15);
            Equal(railGreen.ToArgb(), untouched.ToArgb(), "pace marker leaves unrelated rail pixels untouched");
        }
        Equal("Click to pin", en.PinHint, "English pin hint stays concise");
        Equal("Esc / 点击外部", zh.ClosePinnedHint, "Chinese pinned hint stays concise");
        Equal(
            ("1h · 8.4%/时", "约8时27分用完"),
            zh.QuotaPace(projected, now),
            "Chinese projected exhaustion");
        Equal(
            ("1h · 8.4%/h", "~8h27m empty"),
            en.QuotaPace(projected, now),
            "English projected exhaustion");
        var daily = projected with
        {
            Recent = projected.Recent! with { ObservedSpan = TimeSpan.FromHours(24) },
            ObservedSpan = TimeSpan.FromHours(24),
        };
        Equal(
            ("24h趋势 · 8.4%/时", "约8时27分用完"),
            zh.QuotaPace(daily, now),
            "Chinese weighted daily trend is explicit");
        Equal(
            ("24h trend · 8.4%/h", "~8h27m empty"),
            en.QuotaPace(daily, now),
            "English weighted daily trend is explicit");
        Equal(
            ("6h趋势 · 平稳", string.Empty),
            zh.QuotaPace(new QuotaPaceEstimate(
                QuotaPaceStatus.NoMeaningfulConsumption,
                ObservedSpan: TimeSpan.FromHours(6)), now),
            "quiet six-hour fallback keeps its horizon");
        Equal(
            ("1h · 10%/时", "可撑到重置"),
            zh.QuotaPace(new QuotaPaceEstimate(
                QuotaPaceStatus.ResetsBeforeExhaustion,
                Recent: new QuotaRecentTrend(
                    TimeSpan.FromHours(1),
                    10.4,
                    now.AddHours(10),
                    true,
                    QuotaTrendConfidence.Stable)), now),
            "double-digit pace and reset-first state");
        var reserveReset = now.AddHours(6);
        var reserve = projected with
        {
            Status = QuotaPaceStatus.ResetsBeforeExhaustion,
            Recent = new QuotaRecentTrend(TimeSpan.FromHours(1), 8, now.AddHours(10), true,
                QuotaTrendConfidence.Stable),
            Cycle = new QuotaCyclePace(20, 0, 4, now.AddHours(13), true),
            ForecastExpiresAt = reserveReset,
        };
        Equal(
            ("1h · 8.0%/时", "重置约剩 32%"),
            zh.QuotaPace(reserve, now, reserveReset),
            "Chinese reset reserve uses the same recent rate as the pace label");
        Equal(
            ("1h · 8.0%/h", "~32% at reset"),
            en.QuotaPace(reserve, now, reserveReset),
            "English reset reserve stays in the existing pace row");
        Equal(
            "重置约剩 32%",
            zh.QuotaPace(reserve, now.AddMinutes(5), reserveReset).Right,
            "clock refresh does not count elapsed consumption twice");
        Equal(
            ("Cycle avg · 4.0%/h", "~28% at reset"),
            en.QuotaPace(reserve with { Recent = null }, now, reserveReset),
            "cycle-only reserve uses the cycle projection");
        Equal(
            "重置约剩 28%",
            zh.QuotaPace(reserve with
            {
                Status = QuotaPaceStatus.WaitingForFreshData,
                Recent = null,
            }, now, reserveReset).Right,
            "fresh waiting-state fallback retains its valid cycle reserve");
        Equal(
            "重置约剩 <1%",
            zh.QuotaPace(reserve, now, now.AddHours(10).AddMinutes(-1)).Right,
            "a small positive reserve is not rounded to zero");
        Equal(
            "重置约剩 0%",
            zh.QuotaPace(reserve, now, now.AddHours(10)).Right,
            "exhaustion exactly at reset has no unused quota");
        Equal(
            ("等待新数据", string.Empty),
            zh.QuotaPace(reserve, reserveReset, reserveReset),
            "reset expires the displayed reserve with the existing forecast");
        Equal(
            ("趋势样本收集中", string.Empty),
            zh.QuotaPace(new QuotaPaceEstimate(QuotaPaceStatus.Learning), now),
            "learning state");
        Equal(
            ("1h · steady", string.Empty),
            en.QuotaPace(new QuotaPaceEstimate(
                QuotaPaceStatus.NoMeaningfulConsumption,
                ObservedSpan: TimeSpan.FromHours(1)), now),
            "no-consumption state");
        Equal(
            ("等待新数据", string.Empty),
            zh.QuotaPace(new QuotaPaceEstimate(QuotaPaceStatus.WaitingForFreshData), now),
            "fresh-data state");
        Equal(
            ("Quota exhausted", string.Empty),
            en.QuotaPace(new QuotaPaceEstimate(QuotaPaceStatus.Exhausted), now),
            "exhausted state");
        Equal(
            ("周额度受限", string.Empty),
            zh.QuotaPace(new QuotaPaceEstimate(QuotaPaceStatus.WeeklyBlocked), now),
            "weekly-blocked state");
        Equal(
            ("最近预估 · 8.4%/时", "约8时11分用完"),
            zh.QuotaPace(projected, now.AddMinutes(16)),
            "recent cached pace remains available with an explicit fallback label");
        Equal(
            ("周期均速 · 0.9%/时", "可撑到重置"),
            zh.QuotaPace(new QuotaPaceEstimate(
                QuotaPaceStatus.ResetsBeforeExhaustion,
                new QuotaCyclePace(
                    21,
                    -20,
                    .923,
                    now.AddDays(4),
                    true),
                ValidUntil: now.AddMinutes(-10)), now),
            "cycle-only fallback never pretends to be a recent estimate");

        var screenshotAt = DateTimeOffset.Parse("2026-08-23T15:55:20+08:00");
        var screenshotReset = DateTimeOffset.Parse("2026-08-27T11:29:00+08:00");
        var screenshotCard = PaceCard(
            "codex.screenshot-regression",
            "Codex",
            65,
            screenshotReset,
            screenshotAt) with
        {
            Windows = [new QuotaWindow("7d", 65, screenshotReset, TimeSpan.FromDays(7))],
        };
        var screenshotEstimate = new QuotaPaceTracker().Estimate(
            screenshotCard,
            screenshotCard.Windows.Single(),
            screenshotAt,
            5);
        Equal(
            .85d,
            Math.Round(screenshotEstimate.Cycle!.PercentPerHour!.Value, 2),
            "screenshot regression is the seven-day cycle average");
        Equal(
            ("周期均速 · 0.9%/时", "约1天17时用完"),
            zh.QuotaPace(screenshotEstimate, screenshotAt),
            "the screenshot arithmetic stays intact while its fallback basis is honest");
        Equal(
            ("Cycle avg · 0.9%/h", "~1d17h empty"),
            en.QuotaPace(screenshotEstimate, screenshotAt),
            "English cycle fallback uses the same explicit basis");

        var mismatchTracker = new QuotaPaceTracker();
        var mismatchReset = screenshotAt.AddHours(4);
        var observedMismatchCard = PaceCard(
            "codex.fresh-mismatch",
            "Codex",
            20,
            mismatchReset,
            screenshotAt);
        mismatchTracker.Observe(
            PaceSnapshot(screenshotAt, [observedMismatchCard]),
            screenshotAt);
        var displayedMismatchCard = PaceCard(
            "codex.fresh-mismatch",
            "Codex",
            21,
            mismatchReset,
            screenshotAt);
        var waitingWithFreshCycle = mismatchTracker.Estimate(
            displayedMismatchCard,
            displayedMismatchCard.Windows.Single(),
            screenshotAt,
            5);
        Equal(
            QuotaPaceStatus.WaitingForFreshData,
            waitingWithFreshCycle.Status,
            "a fresh card/history mismatch takes the production waiting path");
        var waitingWithFreshCycleText = zh.QuotaPace(waitingWithFreshCycle, screenshotAt);
        Equal(
            "周期均速 · 21%/时",
            waitingWithFreshCycleText.Left,
            "a fresh card/history mismatch may degrade to an explicitly labeled cycle average");
        Equal(true, waitingWithFreshCycleText.Right.Length > 0, "the valid cycle fallback keeps its ETA detail");
        Equal(
            ("等待新数据", string.Empty),
            zh.QuotaPace(waitingWithFreshCycle with
            {
                ValidUntil = screenshotAt.AddMinutes(-1),
            }, screenshotAt),
            "an expired waiting state does not expose an old cycle ETA");
        Equal(
            ("15m early · 8.0%/h", "until reset"),
            en.QuotaPace(new QuotaPaceEstimate(
                QuotaPaceStatus.ResetsBeforeExhaustion,
                Recent: new QuotaRecentTrend(
                    TimeSpan.FromMinutes(15),
                    8,
                    now.AddHours(10),
                    true,
                    QuotaTrendConfidence.Provisional)), now),
            "provisional short trend is labeled");
    }

    static void TestCodexAccountPopoverPresentation()
    {
        var accounts = new[]
        {
            new CodexAccountInfo("current", "current@example.test", "pro", true),
            new CodexAccountInfo("plus", "plus@example.test", "plus", false),
            new CodexAccountInfo("free", "free@example.test", "free", false),
        };
        var card = new QuotaCard(
            "codex.1",
            ProviderKind.Codex,
            "Codex · 1",
            "pro",
            "#10a37f",
            true,
            [new QuotaWindow("7d", 29, DateTimeOffset.UtcNow.AddDays(4), TimeSpan.FromDays(7))])
        {
            AccountHint = "c***t@example.test",
        };
        var quotas = new[]
        {
            new CodexAccountQuota(
                "current",
                [
                    new QuotaWindow("5h", 12, DateTimeOffset.UtcNow.AddHours(2), TimeSpan.FromHours(5)),
                    new QuotaWindow("7d", 70, DateTimeOffset.UtcNow.AddDays(4), TimeSpan.FromDays(7)),
                ]),
            new CodexAccountQuota(
                "plus",
                [new QuotaWindow("5h", 45, DateTimeOffset.UtcNow.AddHours(2), TimeSpan.FromHours(5))]),
        };
        var zh = NativeText.For("zh-CN");
        Equal("Codex 账号", zh.CodexAccountsHeading, "account popover heading is localized");
        Equal("c***t@example.test", CodexAccountFormatting.MaskEmail(accounts[0].Email), "account popover masks the active email");
        Equal(
            "pro · c***t@example.test",
            QuotaPopoverForm.AccountSubtitle(card, zh),
            "quota popover shows the masked account beside the plan");
        Equal("PRO", QuotaPopoverForm.PlanBadgeLabel(card), "Pro quota uses a plan badge");
        Equal("PLUS", QuotaPopoverForm.PlanBadgeLabel(card with { Badge = "plus" }), "Plus quota uses a plan badge");
        Equal("PRO", PlanBadgePresentation.Label("pro"), "account list uses the shared Pro badge label");
        Equal("PLUS", PlanBadgePresentation.Label("plus"), "account list uses the shared Plus badge label");
        Equal(true, PlanBadgePresentation.TryGetStyle("PRO", out _), "Pro badge has a shared style");
        Equal(true, PlanBadgePresentation.TryGetStyle("PLUS", out _), "Plus badge has a shared style");

        using var popover = new CodexAccountsPopoverForm();
        using var bitmap = popover.RenderForTest(
            accounts,
            card,
            zh,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
            96,
            quotas);
        Equal(
            new Size(
                popover.CurrentLogicalBodyWidth,
                CodexAccountsPopoverForm.LogicalBodyHeightFor(accounts.Length) + 8),
            bitmap.Size,
            "account popover renders at its deterministic logical size");
        Equal(
            true,
            popover.CurrentLogicalBodyWidth < CodexAccountsPopoverForm.LogicalBodyWidth,
            "account popover contracts around its content");
        Equal(
            true,
            Enumerable.Range(0, bitmap.Width)
                .Any(x => Enumerable.Range(0, bitmap.Height).Any(y => bitmap.GetPixel(x, y).A > 0)),
            "account popover produces visible pixels");
    }

    static void TestTaskbarHintPopoverPresentation()
    {
        var detail = NativeText.For("zh-CN").RefreshUpdatedDetail(TimeSpan.FromMinutes(1));
        using var popover = new TaskbarHintPopoverForm();
        using var bitmap = popover.RenderForTest(
            NativeText.For("zh-CN").RefreshNow,
            detail,
            QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
            96);
        Equal(
            new Size(
                popover.CurrentLogicalBodyWidth,
                TaskbarHintPopoverForm.LogicalBodyHeightFor(detail) + 8),
            bitmap.Size,
            "hint popover renders at its deterministic logical size");
        Equal(
            true,
            popover.CurrentLogicalBodyWidth < TaskbarHintPopoverForm.LogicalBodyWidth,
            "short hint popover contracts around its content");
        Equal(
            true,
            Enumerable.Range(0, bitmap.Width)
                .Any(x => Enumerable.Range(0, bitmap.Height).Any(y => bitmap.GetPixel(x, y).A > 0)),
            "hint popover produces visible pixels");
    }
}
