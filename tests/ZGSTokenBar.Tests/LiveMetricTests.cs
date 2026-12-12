using System.Security.Cryptography;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal static class LiveMetricTests
{
    internal static void Run()
    {
        var at = DateTimeOffset.UtcNow;
        var tracker = new ObservedOutputRate();
        CodexResponseSample Response(string id, int start, int end, long count) => new(id, "model", at.AddSeconds(start), at.AddSeconds(end), count);
        CodexLiveRateFeed Feed(CodexResponseSample[] rows, CodexLiveSession[]? sessions = null) => new(at, rows, sessions ?? [], 0);
        var summed = tracker.Observe(Feed([Response("a", -4, 0, 400), Response("b", -1, 0, 30)]), at);
        Check(Math.Abs(summed.Measured - 130) < .001, "Concurrent sessions sum their latest recorded response averages.");
        Check(tracker.Observe(Feed([Response("old", -66, -61, 90000)]), at).RecordedTotal is null,
            "Late historical discovery never becomes a current response rate.");
        var realSample = new CodexResponseSample("real", "model", at.AddSeconds(-39.695), at, 952);
        var realFeed = Feed([realSample]);
        var realRate = tracker.Observe(realFeed, at);
        Check(Math.Abs(realRate.RecordedTotal!.Value - 952 / 39.695) < .00001, "Recorded output is divided by its own response duration.");
        foreach (var delay in new[] { 1, 3, 20, 59 })
            Check(tracker.Observe(realFeed with { CapturedAt = at.AddSeconds(delay) }, at.AddSeconds(delay)).RecordedTotal == realRate.RecordedTotal,
                "A known response average cannot decay simply because no new token event arrived.");
        Check(tracker.Observe(realFeed with { CapturedAt = at.AddSeconds(61) }, at.AddSeconds(61)).RecordedTotal is null,
            "An expired response is unavailable rather than a measured zero.");
        var replacement = tracker.Observe(Feed([realSample, Response("real", -1, 0, 10)]), at);
        Check(replacement.RecordedTotal == 10 && replacement.RecordedAt == at,
            "A new response replaces the previous session sample rather than summing it twice.");
        var multiTurnSameSession = tracker.Observe(Feed(
        [
            new CodexResponseSample("same-sess", "model", at.AddSeconds(-20), at.AddSeconds(-18), 60) { TurnId = "turn-1" },
            new CodexResponseSample("same-sess", "model", at.AddSeconds(-5), at.AddSeconds(-3), 80) { TurnId = "turn-2" },
        ]), at);
        Check(multiTurnSameSession.RecordedTotal is { } latestTurnRate && Math.Abs(latestTurnRate - 40.0) < 0.001,
            "Two completed turns from the same session within 60 seconds report only the newest response rather than summing both.");
        Check(tracker.Observe(Feed([Response("zero", -1, 0, 0)]), at).RecordedTotal == 0,
            "A real recorded zero is distinct from a missing or expired response.");
        var active = new CodexLiveSession("a", "model", "generating", at.AddSeconds(-2), at);
        var estimated = tracker.Observe(Feed([Response("a", -7, -5, 200)], [active]), at);
        Check(Math.Abs(estimated.Estimated - 200d / 3) < .001 && estimated.HasEstimate,
            "Generating uses recent response-weighted speed and exposes the estimated share.");
        Check(estimated.RecordedTotal == 100 && summed.RecordedTotal == summed.Measured,
            "The primary output readout never includes extrapolated tokens");
        var quiet = tracker.Observe(Feed([Response("a", -10, -8, 200)],
            [active with { LastActivity = at.AddSeconds(-6), InFlightStart = at.AddSeconds(-7) }]), at);
        Check(quiet.Estimated == 0, "A stale generation phase cannot extrapolate output for minutes without new log evidence");
        var switched = active with { Model = "new-model" };
        var missingModel = tracker.Observe(Feed([Response("a", -7, -5, 200)], [switched]), at);
        Check(missingModel.Estimated == 0 && missingModel.RecordedTotal == 100,
            "A model switch preserves recorded output while never borrowing it as the new model's estimate.");
        var matchingModel = tracker.Observe(Feed(
            [Response("a", -7, -5, 200), Response("b", -7, -5, 300) with { Model = "new-model" }], [switched]), at);
        Check(matchingModel.Estimated == 100,
            "A new session/model may use recent samples from the same model in another session.");
        Check(tracker.Observe(Feed([Response("b", -65, -63, 200)], [active with { Model = null }]), at).Total is null,
            "An unknown model does not borrow arbitrary models' throughput.");
        var measuredAfterSwitch = tracker.Observe(Feed([Response("a", -3, -1, 200)], [switched]), at);
        Check(measuredAfterSwitch.Measured == 100 && measuredAfterSwitch.Estimated == 0,
            "Restricting estimates preserves real measured output across a model switch.");
        var tools = tracker.Observe(Feed([Response("a", -7, -5, 200)], [active with { Phase = "tools" }]), at);
        Check(tools.RecordedTotal == 100 && tools.Estimated == 0, "Tool time keeps the last recorded response without generation estimates.");
        var overlap = tracker.Observe(Feed([Response("a", -3, -1, 200)], [active with { InFlightStart = at.AddSeconds(-4) }]), at);
        Check(overlap.RecordedTotal == 100 && Math.Abs(overlap.Estimated - 100d / 3) < .001,
            "Estimates begin after the last recorded response and stay excluded from its known average.");
        Check(tracker.Observe(Feed([Response("fast", 0, 0, 30)]), at).Measured == 60,
            "Sub-500ms responses use a bounded interval rather than dividing by zero.");
        Check(tracker.Observe(Feed([]) with { CapturedAt = at.AddMinutes(-1) }, at).Total is null,
            "Expired feeds are unavailable.");
        Check(tracker.Observe(Feed([]), at).Total is null, "No readable session is unavailable, not a measured zero.");
        Check(tracker.Observe(Feed([], [active with { Phase = "idle" }]), at).Total == 0, "An observed idle session has zero current output.");

        // Combined multi-provider feed aggregation and provider breakdown math.
        var codexFeed = new CodexLiveRateFeed(
            at.AddSeconds(-2),
            [new CodexResponseSample("codex-s1", "gpt-5.5", at.AddSeconds(-6), at.AddSeconds(-2), 200)],
            [new CodexLiveSession("codex-s1", "gpt-5.5", "generating", at.AddSeconds(-2), at.AddSeconds(-2))],
            0);
        var extFeed = new CodexLiveRateFeed(
            at.AddSeconds(-1),
            [
                new CodexResponseSample("ext-agy", "gemini-4-neon-xhigh", at.AddSeconds(-11), at.AddSeconds(-1), 300)
                {
                    ProviderId = ExternalProviderTokenLedger.AntigravityProviderId,
                    TurnId = "turn-1",
                },
                new CodexResponseSample("ext-grok", "grok-4.7", at.AddSeconds(-6), at.AddSeconds(-1), 100)
                {
                    ProviderId = ExternalProviderTokenLedger.GrokProviderId,
                    TurnId = "turn-2",
                },
            ],
            [
                new CodexLiveSession("ext-agy", "gemini-4-neon-xhigh", "tools", null, at.AddSeconds(-1))
                {
                    ProviderId = ExternalProviderTokenLedger.AntigravityProviderId,
                    TurnId = "turn-1",
                },
            ],
            0);
        var combinedFeed = ObservedOutputRate.CombineFeeds(codexFeed, extFeed, at);
        var combinedObserved = tracker.Observe(combinedFeed, at);
        Check(combinedObserved.RecordedTotal is { } combinedTot && Math.Abs(combinedTot - 100.0) < 0.01
            && combinedObserved.Generating == 1 && combinedObserved.Tools == 1
            && combinedObserved.ProviderRates.Count == 3
            && combinedObserved.ProviderRates[0].ProviderId == ExternalProviderTokenLedger.CodexProviderId
            && Math.Abs(combinedObserved.ProviderRates[0].SharePercent - 50.0) < 0.01
            && combinedObserved.ProviderRates[1].ProviderId == ExternalProviderTokenLedger.AntigravityProviderId
            && Math.Abs(combinedObserved.ProviderRates[1].SharePercent - 30.0) < 0.01
            && combinedObserved.ProviderRates[2].ProviderId == ExternalProviderTokenLedger.GrokProviderId
            && Math.Abs(combinedObserved.ProviderRates[2].SharePercent - 20.0) < 0.01
            && Math.Abs(combinedObserved.ProviderRates.Sum(p => p.SharePercent) - 100.0) < 0.05
            && combinedObserved.ProviderStatuses[ExternalProviderTokenLedger.CodexProviderId].Generating == 1
            && combinedObserved.ProviderStatuses[ExternalProviderTokenLedger.CodexProviderId].Tools == 0
            && combinedObserved.ProviderStatuses[ExternalProviderTokenLedger.AntigravityProviderId].Generating == 0
            && combinedObserved.ProviderStatuses[ExternalProviderTokenLedger.AntigravityProviderId].Tools == 1,
            "CombineFeeds merges Codex + external feeds into one RecordedTotal with exact ProviderRates and per-provider Generating/Tools statuses.");

        ReaderIntervals(at);
        AllRunningConversations(at);
        SharedConversationRates(at);
        CodexSessionInstanceMapping(at);
        NetworkHistory(at);
        var network = new NetworkUsageSampler();
        Check(network.Observe([new("a", 1000, 2000, 16_000)], 1) is { Received: null, UtilizationPercent: null },
            "Network rates and utilization need a baseline.");
        var rate = network.Observe([new("a", 3000, 3000, 16_000)], 3);
        Check(rate.Received == 1000 && rate.Sent == 500 && rate.ReceivedDelta == 2000 && rate.SentDelta == 1000,
            "Network uses monotonic elapsed time and byte counter deltas.");
        Check(rate.UtilizationPercent == 50, "Network converts bytes to bits and uses the higher direction.");
        Check(network.Observe([new("b", 900000, 900000, 8_000)], 4) is { Received: null, UtilizationPercent: null },
            "A new interface does not produce a phantom spike.");
        Check(network.Observe([new("b", 1, 1, 8_000)], 5) is { Sent: null, UtilizationPercent: null },
            "Network reset is unavailable.");
        Check(network.Observe([new("b", 2, 2)], 6) is { Sent: 1, UtilizationPercent: null },
            "Unknown link speed leaves utilization unavailable while throughput is measured.");
        Check(network.Observe(null, 7).Received is null, "Failed network reads clear the baseline.");
        network.Observe([new("fast", 0, 0, 80_000), new("slow", 0, 0, 8_000), new("unknown", 0, 0)], 8);
        NetworkCounter[] links = [new("fast", 6000, 3000, 80_000), new("slow", 200, 800, 8_000), new("unknown", 38_000, 0)];
        Check(network.Observe(links, 9) is { Received: 44_200, Sent: 3_800, UtilizationPercent: 80 },
            "Network uses the busiest link share, including upload, and retains all throughput totals.");
        Check(network.Observe(links, 10).UtilizationPercent == 0, "A valid idle link measures zero utilization.");
        links[1] = links[1] with { Sent = 2800 };
        Check(network.Observe(links, 11).UtilizationPercent == 100, "Link utilization is capped at 100 percent.");
        Check(NetworkUsageSampler.Compact(1024) == "1K" && NetworkUsageSampler.Compact(null) == "—", "Compact units retain unavailable state.");
        Check(TaskbarMiniLayoutMath.AreaWidth(104, true, MiniAreaIds.LiveMetrics)
                < TaskbarMiniLayoutMath.AreaWidth(104, false, MiniAreaIds.LiveMetrics) * .6,
            "Collapsing rates saves meaningful width even when the expanded module is already compact.");
        var snapshot = new SystemUsageSnapshot(1, 2, 3, 5, 1, null, 0, 4, at.AddMinutes(-1))
        {
            NetworkReceiveBytesPerSecond = 100, NetworkUtilizationPercent = 68,
            ObservedOutputTokensPerSecond = 30, OutputRateCapturedAt = at.AddMinutes(-1),
        };
        Check(snapshot.CurrentOutputRate is null && snapshot.CurrentNetworkReceive is null
            && snapshot.CurrentNetworkUtilizationPercent is null, "Stale display values expire.");
        // Earlier reader/process fixtures may take longer than the display's 15-second TTL on CI.
        // A fresh-display assertion needs its own timestamp, not the suite's initial clock sample.
        var displayAt = DateTimeOffset.UtcNow;
        var estimateOnly = snapshot with { LiveRate = new(displayAt, 20, 0, 20, 1, 0, 1, 0) { RecordedAt = null } };
        Check(estimateOnly.CurrentLiveRate?.Estimated == 20 && estimateOnly.CurrentOutputRate is null,
            "A missing recorded response cannot hide a fresh, separately labelled generation estimate.");
        Check((estimateOnly with { LiveRate = estimateOnly.LiveRate! with { CapturedAt = displayAt.AddSeconds(-16) } }).CurrentLiveRate is null,
            "Fixing fixture freshness must not weaken the real display expiry.");
        var context = SynchronizationContext.Current;
        HoverSurfaces(snapshot with
        {
            TopProcesses = [new("worker", 1, 5, 1234, 0)],
            LiveRate = new LiveOutputRate(displayAt, 12, 10, 2, 1, 0, 1, 0) { RecordedAt = displayAt },
            ObservedOutputTokensPerSecond = 12,
            OutputRateCapturedAt = displayAt,
        });
        Check(ReferenceEquals(context, SynchronizationContext.Current),
            "Native hover checks cannot leak a UI synchronization context into later async checks.");
    }

    private static void HoverSurfaces(SystemUsageSnapshot snapshot)
    {
        var context = SynchronizationContext.Current;
        try { CheckHoverSurfaces(snapshot); }
        finally { SynchronizationContext.SetSynchronizationContext(context); }
    }

    private static void CheckHoverSurfaces(SystemUsageSnapshot snapshot)
    {
        using var popover = new SystemUsagePopoverForm();
        var text = NativeText.For("zh-CN");
        popover.UpdateContent(new SystemUsagePopoverContent(snapshot, false), text);
        Check(!popover.LiveRatesContentForAcceptance, "CPU hover keeps the system surface mode.");
        Check(popover.MetricLabelsForAcceptance.Contains("CPU")
            && !popover.MetricLabelsForAcceptance.Contains("响应均速合计")
            && popover.ProcessRowCountForAcceptance == 1,
            "CPU hover contains CPU metrics and process rows only.");

        popover.UpdateContent(new SystemUsagePopoverContent(snapshot, false, true), text);
        Check(popover.LiveRatesContentForAcceptance, "Rate hover switches to the live surface mode.");
        Check(popover.CurrentLogicalBodyHeight <= 540,
            "Rates, today's token curve and cumulative history fit in a single unscrolled page.");
        Check(popover.MetricLabelsForAcceptance.Contains("响应均速合计")
            && popover.MetricLabelsForAcceptance.Contains("本机接收")
            && !popover.MetricLabelsForAcceptance.Contains("CPU")
            && popover.ProcessRowCountForAcceptance == 0,
            "Rate hover contains output/network metrics without CPU or process rows.");

        var today = new DateOnly(2026, 11, 13);
        var activity = PanelCaptures.ActivityFixture(today, TokenActivityGrain.Daily);
        var capturedAt = snapshot.CapturedAt;
        var backfillTurns = new[]
        {
            new CodexConversationTurn("s1", "t1", "gpt-5.5", "high", capturedAt.AddSeconds(-10), capturedAt, 500, 10, false, true)
            { LiveRate = new ConversationOutputRate("s1", "t1", 40, 0) },
            new CodexConversationTurn("s2", "t2", "gpt-5.5", "medium", capturedAt.AddSeconds(-10), capturedAt, 300, 10, false, true),
            new CodexConversationTurn("s3", "t3", "gpt-5.5", "low", capturedAt.AddMinutes(-2), capturedAt.AddMinutes(-1), 200, 5, true, true),
            new CodexConversationTurn("s4", "t4", "gpt-5.5", "high", capturedAt.AddMinutes(-5), capturedAt.AddMinutes(-4), 100, 4, true, true),
            new CodexConversationTurn("s5", "t5", "gpt-5.5", "medium", capturedAt.AddMinutes(-8), capturedAt.AddMinutes(-7), 150, 6, true, true),
        };
        var rateContent = new SystemUsagePopoverContent(snapshot, false, true)
        {
            Activity = activity,
            Conversations = backfillTurns,
        };
        using (var _ = popover.RenderForTest(rateContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.SessionRowCountForAcceptance == 5,
            "Active session lists backfill recent completed turns up to ten rows.");
        var grainBounds = popover.ActivityGrainToggleBoundsForAcceptance;
        Check(grainBounds.Width > 0, "Activity card exposes non-empty grain toggle bounds.");
        Check(popover.SelectActivityGrainAtLogicalPoint(new System.Drawing.PointF(grainBounds.Right - 10f, grainBounds.Y + grainBounds.Height / 2f))
            && popover.EffectiveActivityGrain == TokenActivityGrain.Weekly,
            "Clicking Weekly on the segmented toggle switches the activity chart grain.");
        popover.UpdateHoverAtLogicalPoint(new System.Drawing.PointF(250, 245));
        Check(popover.HoverHeatmapLabelForAcceptance is { Length: > 0 } weeklyLabel && weeklyLabel.Contains('–') && weeklyLabel.Contains('·')
                && popover.HoverHeatmapBoundsForAcceptance.Width > 0,
            "Hovering a weekly bar reports its week range, token total and target bounds.");
        Check(popover.SelectActivityGrainAtLogicalPoint(new System.Drawing.PointF(grainBounds.X + 10f, grainBounds.Y + grainBounds.Height / 2f))
            && popover.EffectiveActivityGrain == TokenActivityGrain.Daily,
            "Clicking Daily on the segmented toggle switches back to the daily heatmap.");
        popover.UpdateHoverAtLogicalPoint(new System.Drawing.PointF(250, 245));
        Check(popover.HoverHeatmapLabelForAcceptance is { Length: > 0 } dailyLabel && dailyLabel.Contains('/') && dailyLabel.Contains('周') && dailyLabel.Contains('·')
                && popover.HoverHeatmapBoundsForAcceptance.Width > 0,
            "Hovering a daily heatmap cell reports its date, weekday, token total and target bounds.");
        popover.UpdateHoverAtLogicalPoint(null);
        Check(popover.HoverHeatmapLabelForAcceptance is null && popover.HoverHeatmapBoundsForAcceptance.IsEmpty,
            "Leaving the heatmap clears the hover readout and target bounds.");

        popover.UpdateContent(new SystemUsagePopoverContent(snapshot, true), text);
        Check(!popover.LiveRatesContentForAcceptance && popover.ProcessRowCountForAcceptance == 1,
            "Switching back to a pinned CPU hover restores only CPU details.");

        var breakdown = new ProviderTokenBreakdown(new Dictionary<TokenBreakdownPeriod, IReadOnlyList<ProviderTokenShare>>
        {
            [TokenBreakdownPeriod.Today] =
            [
                new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 800_000_000, 80.0)
                { CacheHitPercent = 98.5, InputTokens = 790_000_000, CacheReadTokens = 778_150_000 },
                new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 200_000_000, 20.0)
                { CacheHitPercent = 87.0, InputTokens = 195_000_000, CacheReadTokens = 169_650_000 },
            ],
            [TokenBreakdownPeriod.Week] =
            [
                new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 6_800_000_000, 68.0)
                { CacheHitPercent = 98.4, InputTokens = 6_700_000_000, CacheReadTokens = 6_592_800_000 },
                new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 2_000_000_000, 20.0)
                { CacheHitPercent = 88.0, InputTokens = 1_950_000_000, CacheReadTokens = 1_716_000_000 },
                new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 800_000_000, 8.0)
                { CacheHitPercent = 85.2, InputTokens = 780_000_000, CacheReadTokens = 664_560_000 },
                new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 400_000_000, 4.0)
                { CacheHitPercent = 91.5, InputTokens = 390_000_000, CacheReadTokens = 356_850_000, CacheWriteTokens = 21_000_000 },
            ],
            [TokenBreakdownPeriod.ThirtyDays] =
            [
                new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 24_000_000_000, 96.0)
                { CacheHitPercent = 98.2, InputTokens = 23_800_000_000, CacheReadTokens = 23_371_600_000 },
                new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 1_000_000_000, 4.0)
                { CacheHitPercent = 86.5, InputTokens = 980_000_000, CacheReadTokens = 847_700_000 },
            ],
            [TokenBreakdownPeriod.AllTime] =
            [
                new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 880_000_000_000, 99.94)
                { CacheHitPercent = 98.1, InputTokens = 870_000_000_000, CacheReadTokens = 853_470_000_000 },
                new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 350_000_000, 0.04)
                { CacheHitPercent = 86.0, InputTokens = 340_000_000, CacheReadTokens = 292_400_000 },
                new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 120_000_000, 0.014)
                { CacheHitPercent = 84.8, InputTokens = 115_000_000, CacheReadTokens = 97_520_000 },
                new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 50_000_000, 0.006)
                { CacheHitPercent = 91.0, InputTokens = 48_000_000, CacheReadTokens = 43_680_000, CacheWriteTokens = 2_800_000 },
            ],
        });
        // Rate-breakdown bar in top headline card + hover tooltip without breaking height/heatmap tests.
        var rateAt = DateTimeOffset.UtcNow;
        var multiRateSnapshot = snapshot with
        {
            ObservedOutputTokensPerSecond = 100.0,
            OutputRateCapturedAt = rateAt,
            LiveRate = new LiveOutputRate(rateAt, 112.0, 100.0, 12.0, 2, 1, 4, 0)
            {
                RecordedAt = rateAt,
                ProviderRates =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 50.0, 12.0, 50.0),
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 30.0, 0, 30.0),
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 20.0, 0, 20.0),
                ],
            },
        };
        var breakdownContent = rateContent with
        {
            Snapshot = multiRateSnapshot,
            ProviderBreakdown = breakdown,
            Cache = new TokenCacheStats(900_000_000, 12_000_000, 96.4, 97.1),
        };
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var unifiedHeight = popover.CurrentLogicalBodyHeight;
        Check(unifiedHeight <= 510,
            "Unified rates panel with period cache detail fits compactly inside the single unscrolled page budget.");
        var rateBar = popover.RateBreakdownBarBoundsForAcceptance;
        Check(rateBar.Width > 0, "Top speed card exposes non-empty rate breakdown bar bounds.");
        popover.UpdateHoverAtLogicalPoint(new System.Drawing.PointF(rateBar.X + 10f, rateBar.Y + rateBar.Height / 2f));
        Check(popover.HoverRateBreakdownLabelForAcceptance is { Length: > 0 } rateTip
            && rateTip.Contains("Codex", StringComparison.Ordinal)
            && rateTip.Contains("tok/s", StringComparison.Ordinal),
            "Hovering the top rate breakdown bar reports provider share and tok/s.");
        popover.UpdateHoverAtLogicalPoint(null);
        Check(popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.Week,
            "Multi-provider breakdown defaults to Week.");

        var bounds = popover.BreakdownPeriodBoundsForAcceptance;
        var slotW = bounds.Width / 4f;
        var slotY = bounds.Y + bounds.Height / 2f;
        Check(popover.SelectBreakdownPeriodAtLogicalPoint(new System.Drawing.PointF(bounds.X + slotW * 0.5f, slotY))
            && popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.Today,
            "Clicking Day switches breakdown to Today.");
        Check(popover.CurrentLogicalBodyHeight == unifiedHeight,
            "Switching between 4-provider and 2-provider periods keeps popover height completely stable with zero jump.");
        Check(popover.SelectBreakdownPeriodAtLogicalPoint(new System.Drawing.PointF(bounds.X + slotW * 2.5f, slotY))
            && popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.ThirtyDays,
            "Clicking 30d switches breakdown to ThirtyDays.");
        Check(popover.SelectBreakdownPeriodAtLogicalPoint(new System.Drawing.PointF(bounds.X + slotW * 3.5f, slotY))
            && popover.SelectedBreakdownPeriodForAcceptance == TokenBreakdownPeriod.AllTime,
            "Clicking All switches breakdown to AllTime.");
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.CurrentLogicalBodyHeight == unifiedHeight,
            "AllTime period keeps the exact same logical body height.");

        // Unified period bar: All-scope segments by active providers without obstructing tooltips.
        Check(popover.BreakdownRowBoundsForAcceptance.Count == 0
            && popover.AllScopeBarSegmentCountForAcceptance == 4,
            "All-scope view segments the period bar across all 4 active providers without duplicate rows or hover tooltips.");
        var allCacheBar = popover.BreakdownBarBoundsForAcceptance;
        popover.UpdateHoverAtLogicalPoint(new System.Drawing.PointF(allCacheBar.Right - 10f, allCacheBar.Y + allCacheBar.Height / 2f));
        Check(popover.HoverBreakdownLabelForAcceptance is null,
            "Hovering the cache bar never pops up a redundant tooltip covering the summary row.");
        popover.UpdateHoverAtLogicalPoint(null);

        // Hovering the rightmost heatmap cell still renders a tooltip clamped strictly inside the left card column.
        popover.UpdateHoverAtLogicalPoint(new System.Drawing.PointF(268f, 245f));
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var tipBounds = popover.LastHoverTooltipBoundsForAcceptance;
        Check(tipBounds.Width > 0 && tipBounds.Left >= 13.5f && tipBounds.Right <= 286.5f,
            "Heatmap hover tooltip stays clamped inside the left card column and never overflows into the sessions panel.");
        popover.UpdateHoverAtLogicalPoint(null);

        // Pinned header text ("已固定 · Esc 关闭") stays clear of the draggable scope pills without clipping.
        using (var _ = popover.RenderForTest(breakdownContent with { Pinned = true }, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var pinnedPills = popover.ScopePillBoundsForAcceptance;
        Check(pinnedPills.Count >= 3 && pinnedPills[^1].Bounds.Right <= 525f,
            "Pinned header leaves ample room for the full Esc hint without colliding with scope pills.");
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }

        // Top-bar scope pills: single-agent isolation, identical window height (no jump), Back-to-All, and drag-to-reorder.
        var scopePills = popover.ScopePillBoundsForAcceptance;
        Check(scopePills.Count >= 3 && scopePills[0].ProviderId is null,
            "Top bar exposes All plus per-agent scope pills when multiple providers exist.");
        var agyPill = scopePills.First(p => p.ProviderId == ExternalProviderTokenLedger.AntigravityProviderId);
        Check(popover.SelectProviderScopeAtLogicalPoint(new System.Drawing.PointF(agyPill.Bounds.X + 4f, agyPill.Bounds.Y + 4f))
            && popover.SelectedProviderScopeForAcceptance == ExternalProviderTokenLedger.AntigravityProviderId,
            "Clicking AGY top-bar scope pill filters the entire popover to AGY.");
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.CurrentLogicalBodyHeight == unifiedHeight,
            "Switching between All and a single-agent scope keeps popover height 100% identical (zero resize jump).");
        Check(popover.BaselineStripBoundsForAcceptance.IsEmpty,
            "Selecting a single agent without its own Aggregated.ByProvider snapshot never falls back to the All-scope heatmap or baseline.");
        Check(popover.SingleAgentCacheDetailVisibleForAcceptance
            && popover.BreakdownRowBoundsForAcceptance.Count == 0
            && popover.AllScopeBarSegmentCountForAcceptance == 0,
            "Scoped single-agent view switches the bar to single-agent cache composition without redundant hover rows.");
        Check(popover.SessionRowCountForAcceptance == 0,
            "When scoped to AGY with Codex-only conversations, the active-sessions list filters strictly to AGY.");
        var backToAll = popover.BackToAllBoundsForAcceptance;
        Check(backToAll.Width > 0, "Single-agent cache detail exposes a clickable Back-to-All action.");
        Check(popover.SelectProviderScopeAtLogicalPoint(new System.Drawing.PointF(backToAll.X + 4f, backToAll.Y + 4f))
            && popover.SelectedProviderScopeForAcceptance is null
            && !popover.SingleAgentCacheDetailVisibleForAcceptance,
            "Clicking Back-to-All cleanly restores the All-agent view.");
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.CurrentLogicalBodyHeight == unifiedHeight,
            "Returning to All-scope keeps popover height identical.");
        Check(popover.BaselineStripBoundsForAcceptance.Width > 0,
            "Deduplicated activity card retains the compact Day avg / Week avg baseline strip.");
        Check(popover.BreakdownSummaryBoundsForAcceptance.Width > 0
            && popover.BreakdownSummaryTotalForAcceptance is { Length: > 0 } allTotalText
            && popover.BreakdownSummaryCacheHitForAcceptance is { } allCacheHit
            && Math.Abs(allCacheHit - 98.1) < 0.2,
            "Breakdown summary row shows same-period AllTime total and weighted composite cache rate.");

        var (todaySum, todayCompositeCache) = SystemUsagePopoverForm.ComputePeriodSummary(
            breakdown.For(TokenBreakdownPeriod.Today), null);
        Check(todaySum == 1_000_000_000L
            && todayCompositeCache is { } tc
            && Math.Abs(tc - 96.22) < 0.1,
            "ComputePeriodSummary calculates exact same-period sum and input-weighted composite cache rate.");

        // Drag-to-reorder provider tabs: All remains pinned at index 0, drag commits persisted order without changing selected scope.
        string[]? persistedOrder = null;
        popover.ProviderOrderChanged += (_, order) => persistedOrder = order;
        var pillsBefore = popover.ScopePillBoundsForAcceptance;
        var firstProvider = pillsBefore[1];
        var secondProvider = pillsBefore[2];
        var dragDown = new System.Drawing.PointF(secondProvider.Bounds.X + secondProvider.Bounds.Width / 2f, secondProvider.Bounds.Y + secondProvider.Bounds.Height / 2f);
        var dragMove = new System.Drawing.PointF(firstProvider.Bounds.X + 2f, dragDown.Y);
        Check(popover.SimulateScopePillDragForAcceptance(dragDown, dragMove, dragMove),
            "Dragging a provider pill past its neighbor completes cleanly.");
        Check(popover.SelectedProviderScopeForAcceptance is null,
            "Dragging a provider pill reorders tabs without triggering an accidental scope switch.");
        Check(persistedOrder is { Length: >= 2 }
            && string.Equals(persistedOrder[0], secondProvider.ProviderId, StringComparison.Ordinal),
            "Reordering emits the new provider order with the dragged provider moved first.");
        using (var _ = popover.RenderForTest(breakdownContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var pillsAfter = popover.ScopePillBoundsForAcceptance;
        Check(pillsAfter[0].ProviderId is null
            && string.Equals(pillsAfter[1].ProviderId, secondProvider.ProviderId, StringComparison.Ordinal),
            "After drag reorder, All remains pinned at index 0 and the dragged provider renders in slot 1.");
        // Slight rightward drag from the left half of tab 2 must NOT jump tab 2 leftward to slot 0.
        var orderBeforeNudge = popover.CurrentProviderOrderForAcceptance;
        var tab2 = pillsAfter[2];
        var nudgeDown = new System.Drawing.PointF(tab2.Bounds.Left + 2f, tab2.Bounds.Y + tab2.Bounds.Height / 2f);
        var nudgeMove = new System.Drawing.PointF(nudgeDown.X + 5f, nudgeDown.Y);
        Check(popover.SimulateScopePillDragForAcceptance(nudgeDown, nudgeMove, nudgeMove)
            && popover.CurrentProviderOrderForAcceptance.SequenceEqual(orderBeforeNudge, StringComparer.Ordinal),
            "Dragging the second provider tab slightly rightward inside its own bounds never jumps it leftward to index 0.");

        // Proportional cache bar keeps all 3 segments inside bar bounds even at 99.8% / 0.1% / 0.1% ratios,
        // and compact share percent rounds 0.5% away from zero instead of to 0%.
        var extremeSegs = SystemUsagePopoverForm.LayoutProportionalBar(
            new System.Drawing.RectangleF(20f, 358f, 260f, 5f),
            [(9980L, System.Drawing.Color.Green), (10L, System.Drawing.Color.Blue), (10L, System.Drawing.Color.Gray)]);
        Check(extremeSegs.Count == 3
            && extremeSegs.All(s => s.Rect.Width >= 2.9f)
            && extremeSegs[^1].Rect.Right <= 280.1f,
            "Single-agent 3-segment cache bar redistributes minimum-width deficit so the trailing segment never clips outside bounds.");
        Check(SystemUsagePopoverForm.FormatCompactSharePercent(0.5, 3) == "1%",
            "Compact provider legend rounds exact 0.5% away from zero to 1% rather than 0%.");

        Check(AppSettings.CopyUsageProviderOrder(["  AGY ", "codex", "AGY", "../bad", "grok"])
            .SequenceEqual(["agy", "codex", "grok"], StringComparer.Ordinal),
            "AppSettings.CopyUsageProviderOrder normalizes, deduplicates, and rejects invalid provider IDs.");

        // Scrollable active sessions (21 rows across 4 models) + model summary strip, hover breakdown card, chip filtering, and scrollbar drag.
        var manyTurns = new List<CodexConversationTurn>(21);
        for (var i = 1; i <= 14; i++)
        {
            manyTurns.Add(new CodexConversationTurn($"codex-{i:00}", $"t-c-{i}", "gpt-6.2-sol", "max", capturedAt.AddSeconds(-30), capturedAt.AddSeconds(-i), 600, 15, false, true)
            {
                ProviderId = ExternalProviderTokenLedger.CodexProviderId,
                InstanceLabel = i % 2 == 0 ? "Codex · 2" : "Codex · 1",
                InstanceNumber = i % 2 == 0 ? 2 : 1,
                Title = $"Codex active task #{i}",
                LiveRate = new ConversationOutputRate($"codex-{i:00}", $"t-c-{i}", 42.0 - i, 0),
                InputTokens = 100_000,
                CachedInputTokens = 96_000,
            });
        }
        for (var i = 1; i <= 4; i++)
        {
            manyTurns.Add(new CodexConversationTurn($"agy-{i:00}", $"t-a-{i}", "gemini-4-neon-xhigh", null, capturedAt.AddSeconds(-25), capturedAt.AddSeconds(-i), 450, 12, false, false)
            {
                ProviderId = ExternalProviderTokenLedger.AntigravityProviderId,
                InstanceLabel = "AGY",
                Title = $"AGY active task #{i}",
                LiveRate = new ConversationOutputRate($"agy-{i:00}", $"t-a-{i}", 35.5 - i, 0) { ProviderId = ExternalProviderTokenLedger.AntigravityProviderId },
                InputTokens = 80_000,
                CachedInputTokens = 76_000,
            });
        }
        for (var i = 1; i <= 2; i++)
        {
            manyTurns.Add(new CodexConversationTurn($"claude-{i:00}", $"t-cl-{i}", "claude-opus-5-5", "high", capturedAt.AddSeconds(-20), capturedAt.AddSeconds(-i), 320, 10, false, false)
            {
                ProviderId = ExternalProviderTokenLedger.ClaudeProviderId,
                InstanceLabel = "Claude",
                Title = $"Claude active task #{i}",
                LiveRate = new ConversationOutputRate($"claude-{i:00}", $"t-cl-{i}", 18.0 - i, 0) { ProviderId = ExternalProviderTokenLedger.ClaudeProviderId },
            });
        }
        manyTurns.Add(new CodexConversationTurn("grok-01", "t-g-1", "grok-4.7", "high", capturedAt.AddSeconds(-15), capturedAt, 210, 8, false, false)
        {
            ProviderId = ExternalProviderTokenLedger.GrokProviderId,
            InstanceLabel = "Grok",
            Title = "Grok active task #1",
            LiveRate = new ConversationOutputRate("grok-01", "t-g-1", 11.2, 0) { ProviderId = ExternalProviderTokenLedger.GrokProviderId },
        });

        var scrollableContent = breakdownContent with { Conversations = manyTurns };
        using (var _ = popover.RenderForTest(scrollableContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.CurrentLogicalBodyHeight == unifiedHeight,
            "Adding the model summary strip and scrollable session list never increases popover height.");
        Check(popover.SessionRowCountForAcceptance == 21
            && popover.ActiveSessionCountForAcceptance == 21
            && popover.VisibleSessionRowCountForAcceptance == 10
            && popover.MaxSessionScrollIndexForAcceptance == 11,
            "All 21 active conversations remain accessible with 10 visible rows per viewport and max scroll index 11.");
        Check(popover.ModelSummaryForAcceptance.TotalSessions == 21
            && popover.ModelSummaryForAcceptance.KnownModelCount == 4
            && popover.ModelSummaryForAcceptance.Models[0].Model == "gpt-6.2-sol"
            && popover.ModelSummaryForAcceptance.Models[0].SessionCount == 14
            && popover.ModelSummaryForAcceptance.Models[1].Model == "gemini-4-neon-xhigh"
            && popover.ModelSummaryForAcceptance.Models[1].SessionCount == 4,
            "Model summary aggregates total conversations and distinct models sorted by session count.");

        var sessPanel = popover.SessionsPanelBoundsForAcceptance;
        var modelBadge = popover.ModelSummaryBadgeBoundsForAcceptance;
        var modelChips = popover.ModelChipBoundsForAcceptance;
        Check(sessPanel.Width > 0 && modelBadge.Width > 0 && modelChips.Count >= 3
            && modelChips.Any(chip => chip.IsOverflow),
            "Header exposes the model-count badge and model chips with overflow indicator when 4 models exceed one line.");

        // Wheel outside the right panel is ignored; partial wheel deltas accumulate; 120 delta advances 3 rows.
        var leftPoint = new System.Drawing.PointF(120f, 200f);
        var rightPoint = new System.Drawing.PointF(sessPanel.X + sessPanel.Width / 2f, sessPanel.Y + sessPanel.Height / 2f);
        Check(!popover.ScrollSessionsByWheelDelta(-120, leftPoint) && popover.SessionScrollIndexForAcceptance == 0,
            "Mouse wheel over the left column never scrolls the right sessions list.");
        var initialFirstId = popover.VisibleSessionIdsForAcceptance[0];
        Check(popover.ScrollSessionsByWheelDelta(-20, rightPoint) && popover.SessionScrollIndexForAcceptance == 0,
            "Sub-threshold touchpad wheel delta accumulates without jumping.");
        Check(popover.ScrollSessionsByWheelDelta(-20, rightPoint) && popover.SessionScrollIndexForAcceptance == 1,
            "Accumulated touchpad wheel delta smoothly advances by one row.");
        Check(popover.ScrollSessionsByWheelDelta(-120, rightPoint) && popover.SessionScrollIndexForAcceptance == 4
            && popover.VisibleSessionIdsForAcceptance[0] != initialFirstId,
            "Standard mouse wheel notch scrolls 3 rows down and updates visible session rows.");

        // Live 1s refresh preserves current scroll offset.
        popover.UpdateContent(scrollableContent with { TodayTokens = (scrollableContent.TodayTokens ?? 0) + 1 }, text);
        Check(popover.SessionScrollIndexForAcceptance == 4,
            "Live content refresh preserves the user's current session scroll offset.");

        // Scrollbar thumb drag reaches the end of the 21-session list cleanly.
        using (var _ = popover.RenderForTest(scrollableContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var thumb = popover.ScrollbarThumbBoundsForAcceptance;
        Check(thumb.Width > 0 && thumb.Height >= 22f, "Scrollable session list paints a slim thumb inside the right card.");
        var dragThumbDown = new System.Drawing.PointF(thumb.X + thumb.Width / 2f, thumb.Y + thumb.Height / 2f);
        var dragThumbBottom = new System.Drawing.PointF(dragThumbDown.X, sessPanel.Bottom - 20f);
        Check(popover.SimulateScrollbarDragForAcceptance(dragThumbDown, dragThumbBottom, dragThumbBottom)
            && popover.SessionScrollIndexForAcceptance == popover.MaxSessionScrollIndexForAcceptance,
            "Dragging the scrollbar thumb reaches the final page of active sessions.");

        // Hovering the model-count badge opens the all-models overview; hovering individual model chips opens each model's own detail card.
        var badgeHoverPt = new System.Drawing.PointF(modelBadge.X + modelBadge.Width / 2f, modelBadge.Y + modelBadge.Height / 2f);
        popover.UpdateHoverAtLogicalPoint(badgeHoverPt);
        using (var _ = popover.RenderForTest(scrollableContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var modelCard = popover.LastModelSummaryTooltipBoundsForAcceptance;
        Check(popover.HoverModelSummaryVisibleForAcceptance
            && popover.HoverModelOverviewVisibleForAcceptance
            && popover.HoverModelDetailKeyForAcceptance is null
            && modelCard.Width > 0
            && modelCard.Left >= sessPanel.Left
            && modelCard.Right <= sessPanel.Right
            && modelCard.Bottom <= sessPanel.Bottom,
            "Hovering the model summary badge renders the multi-model overview card cleanly inside the right panel.");

        var gptChip = modelChips.First(c => string.Equals(c.ModelKey, "gpt-6.2-sol", StringComparison.OrdinalIgnoreCase));
        var gptChipPt = new System.Drawing.PointF(gptChip.Bounds.X + gptChip.Bounds.Width / 2f, gptChip.Bounds.Y + gptChip.Bounds.Height / 2f);
        popover.UpdateHoverAtLogicalPoint(gptChipPt);
        using (var _ = popover.RenderForTest(scrollableContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        var gptCard = popover.LastModelSummaryTooltipBoundsForAcceptance;
        Check(popover.HoverModelSummaryVisibleForAcceptance
            && !popover.HoverModelOverviewVisibleForAcceptance
            && popover.HoverModelDetailKeyForAcceptance == "gpt-6.2-sol"
            && gptCard.Width > 0
            && gptCard.Left >= sessPanel.Left
            && gptCard.Right <= sessPanel.Right,
            "Hovering the gpt-6.2-sol chip renders a dedicated single-model detail card for gpt-6.2-sol.");

        var agyChip = modelChips.First(c => string.Equals(c.ModelKey, "gemini-4-neon-xhigh", StringComparison.OrdinalIgnoreCase));
        var agyChipPt = new System.Drawing.PointF(agyChip.Bounds.X + agyChip.Bounds.Width / 2f, agyChip.Bounds.Y + agyChip.Bounds.Height / 2f);
        popover.UpdateHoverAtLogicalPoint(agyChipPt);
        using (var _ = popover.RenderForTest(scrollableContent, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.HoverModelSummaryVisibleForAcceptance
            && !popover.HoverModelOverviewVisibleForAcceptance
            && popover.HoverModelDetailKeyForAcceptance == "gemini-4-neon-xhigh",
            "Moving hover from one model chip to another updates the detail card to the newly hovered model.");

        var overflowChip = modelChips.First(c => c.IsOverflow);
        var overflowChipPt = new System.Drawing.PointF(overflowChip.Bounds.X + overflowChip.Bounds.Width / 2f, overflowChip.Bounds.Y + overflowChip.Bounds.Height / 2f);
        popover.UpdateHoverAtLogicalPoint(overflowChipPt);
        Check(popover.HoverModelSummaryVisibleForAcceptance
            && popover.HoverModelOverviewVisibleForAcceptance
            && popover.HoverModelDetailKeyForAcceptance is null,
            "Hovering the +N overflow chip opens the all-models overview card.");
        popover.UpdateHoverAtLogicalPoint(null);

        // Clicking a model chip filters the session list to that model and resets scroll to 0; clicking again clears.
        Check(popover.SelectModelFilterAtLogicalPoint(gptChipPt)
            && popover.SelectedModelFilterForAcceptance == "gpt-6.2-sol"
            && popover.SessionRowCountForAcceptance == 14
            && popover.SessionScrollIndexForAcceptance == 0
            && popover.MaxSessionScrollIndexForAcceptance == 4,
            "Clicking a model chip filters the scrollable list strictly to that model and resets scroll.");
        Check(popover.SelectModelFilterAtLogicalPoint(gptChipPt)
            && popover.SelectedModelFilterForAcceptance is null
            && popover.SessionRowCountForAcceptance == 21,
            "Clicking the active model chip again clears the model filter.");

        var stationaryPointer = new System.Drawing.PointF(gptChip.Bounds.X + 8f, gptChipPt.Y);
        popover.UpdateHoverAtLogicalPoint(stationaryPointer);
        Check(popover.HoverModelDetailKeyForAcceptance == "gpt-6.2-sol", "The pointer initially targets the first model chip.");
        var reordered = scrollableContent with
        {
            Conversations = manyTurns.Select((turn, index) => index < 8 ? turn with { Model = "gemini-4-neon-xhigh" } : turn).ToArray(),
        };
        using (var _ = popover.RenderForTest(reordered, text, QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 96)) { }
        Check(popover.ModelChipBoundsForAcceptance.Single(chip => chip.Bounds.Contains(stationaryPointer)).ModelKey == "gemini-4-neon-xhigh"
            && popover.HoverModelDetailKeyForAcceptance == "gemini-4-neon-xhigh"
            && !popover.LastModelSummaryTooltipBoundsForAcceptance.IsEmpty,
            "Refreshing the chip order retargets the visible detail tooltip without a mouse move.");
    }
    internal static void Render(string directory)
    {
        Directory.CreateDirectory(directory);
        foreach (var dpi in new[] { 96, 144, 192 })
        {
            var at = DateTimeOffset.UtcNow;
            using var form = new BarForm(new AppSettings { Locale = "zh-CN", EnableAnimations = false },
                new QuotaSnapshot([], [], at), renderOnly: true, renderDpi: dpi);
            var original = form.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.SystemMetrics);
            form.SetCodexTokenUsage(new CodexTokenUsageSummary(1000, 642203161989, 12, at));
            form.SetSystemUsage(new SystemUsageSnapshot(34, 32UL << 30, 32UL << 30, 64UL << 30, 12, "3D", 2, 16, at)
            {
                DiskActivePercent = 22, NetworkUtilizationPercent = 68,
                NetworkReceiveBytesPerSecond = 12.5 * 1024 * 1024, NetworkSendBytesPerSecond = 128 * 1024, NetworkInterfaces = 1,
                NetworkHistory = new(at.AddDays(-2), 32_000_000_000, 12_000_000_000, at, false),
            });
            form.SetLiveOutputRate(new(at, 53.2, 33.2, 20, 2, 1, 4, 0) { RecordedAt = at });
            Check(form.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.SystemMetrics) == original,
                "Live readouts cannot change the CPU area's saved layout.");
            Check(form.GetMiniAreaStates().Count(area => area.AreaId == MiniAreaIds.LiveMetrics) == 1,
                "Rates use their own existing-style Mini area.");
            form.CreateControl();
            foreach (var collapsed in new[] { true, false })
            {
                form.SetMiniAreaFromCommand(MiniAreaIds.LiveMetrics, collapsed, null);
                using var bitmap = new System.Drawing.Bitmap(form.ClientSize.Width, form.ClientSize.Height);
                form.DrawToBitmap(bitmap, new System.Drawing.Rectangle(System.Drawing.Point.Empty, bitmap.Size));
                bitmap.Save(Path.Combine(directory, $"live-rates-{(collapsed ? "collapsed" : "expanded")}-{dpi}dpi.png"), System.Drawing.Imaging.ImageFormat.Png);
            }
            var expandedWidth = form.ClientSize.Width;
            foreach (var value in new double?[] { 0, 999.9, 1200, 1234567, null })
            {
                form.SetLiveOutputRate(new(at, value, value ?? 0, 0, 0, 0, 4, 0) { RecordedAt = value is null ? null : at });
                form.SetMiniAreaFromCommand(MiniAreaIds.LiveMetrics, true, null);
                using var bitmap = new System.Drawing.Bitmap(form.ClientSize.Width, form.ClientSize.Height);
                form.DrawToBitmap(bitmap, new System.Drawing.Rectangle(System.Drawing.Point.Empty, bitmap.Size));
                // The glass dock keeps a fixed window width, so collapsing never widens it and magnitude never does either.
                Check(form.ClientSize.Width <= expandedWidth, "Output magnitude cannot expand the collapsed slot.");
                bitmap.Save(Path.Combine(directory, $"live-rates-narrow-{(value?.ToString(System.Globalization.CultureInfo.InvariantCulture) ?? "unknown")}-{dpi}dpi.png"), System.Drawing.Imaging.ImageFormat.Png);
            }
            form.SetLiveOutputRate(new(at, 53.2, 33.2, 20, 2, 1, 4, 0) { RecordedAt = at });
            foreach (var locale in new[] { "zh-CN", "en" })
            {
                foreach (var isLive in new[] { true, false })
                {
                    using var popover = new SystemUsagePopoverForm();
                    using var bitmap = popover.RenderForTest(new SystemUsagePopoverContent(form.LiveMetrics, false, isLive),
                        NativeText.For(locale), QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), dpi);
                    bitmap.Save(Path.Combine(directory, $"hover-{(isLive ? "rates" : "cpu")}-{locale}-{dpi}dpi.png"), System.Drawing.Imaging.ImageFormat.Png);
                }
                var samples = new[]
                {
                    ("estimated", form.LiveMetrics with { LiveRate = new(at, 44.2, 0, 44.2, 2, 3, 12, 0), ObservedOutputTokensPerSecond = null }),
                    ("unavailable", form.LiveMetrics with { LiveRate = null, ObservedOutputTokensPerSecond = null, NetworkReceiveBytesPerSecond = null, NetworkSendBytesPerSecond = null }),
                    ("large", form.LiveMetrics with { LiveRate = new(at, 12345.6, 12000, 345.6, 48, 24, 72, 3) { RecordedAt = at }, ObservedOutputTokensPerSecond = 12000 })
                };
                foreach (var (name, sample) in samples)
                {
                    using var popover = new SystemUsagePopoverForm();
                    using var bitmap = popover.RenderForTest(new SystemUsagePopoverContent(sample, true, true),
                        NativeText.For(locale), QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), dpi);
                    bitmap.Save(Path.Combine(directory, $"hover-rates-{name}-{locale}-{dpi}dpi.png"), System.Drawing.Imaging.ImageFormat.Png);
                }
            }
            Check(form.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.SystemMetrics) == original,
                "Collapsing rates preserves CPU state.");
        }
    }
    private static void NetworkHistory(DateTimeOffset at)
    {
        var directory = Path.Combine(Path.GetTempPath(), "tokenbar-network-history-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(directory);
        try
        {
            var path = Path.Combine(directory, NetworkTrafficLedger.FileName);
            var sentinel = Path.Combine(directory, "settings.json");
            File.WriteAllText(sentinel, "preserve original settings");
            var first = new NetworkTrafficLedger(directory);
            Check(first.Observe(null, null, at) is null && !File.Exists(path),
                "Missing observations cannot invent historical traffic.");
            var initial = first.Observe(1000, 2000, at)!;
            Check(initial.TotalBytes == 3000 && initial.Since == at, "Traffic starts at the first observed delta.");
            Check(first.Observe(100, 200, at.AddSeconds(1))!.TotalBytes == 3300, "Unsaved observed bytes remain in the live total.");
            first.Flush(at.AddSeconds(2));
            first.Flush(at.AddSeconds(2));
            var resumed = new NetworkTrafficLedger(directory);
            Check(resumed.Observe(null, null, at.AddSeconds(3))!.TotalBytes == 3300, "A repeated checkpoint cannot duplicate bytes.");
            var next = resumed.Observe(400, 500, at.AddSeconds(4))!;
            Check(next.TotalBytes == 4200 && next.Since == at, "Restart preserves totals and their original start time.");
            first.Observe(1, 1, at.AddSeconds(40));
            Check(first.SaveFailed && new NetworkTrafficLedger(directory).Observe(null, null, at.AddSeconds(41))!.TotalBytes == 4200,
                "An obsolete writer cannot replace a newer checkpoint.");
            var pending = new NetworkTrafficLedger(directory);
            File.Delete(path);
            Check(pending.Observe(1, 1, at.AddSeconds(42))!.TotalBytes == 4202 && pending.SaveFailed && !File.Exists(path),
                "A missing checkpoint cannot silently reset previously loaded totals.");
            File.WriteAllText(path, "{broken}");
            var broken = new NetworkTrafficLedger(directory);
            Check(broken.Observe(100, 200, at.AddSeconds(42)) is null && broken.SaveFailed && File.ReadAllText(path) == "{broken}",
                "Malformed history is preserved, never replaced by zero totals.");
            Check(File.ReadAllText(sentinel) == "preserve original settings", "Network history never rewrites settings.");
            Check(NetworkUsageSampler.Total(1024L * 1024 * 1024) == "1.00 GB", "Cumulative traffic keeps byte units separate from per-second rates.");
            Check(NetworkUsageSampler.Total((long)(1.4 * (1L << 40))) == "1.40 TB" && NetworkUsageSampler.Total((long)(12.54 * (1L << 30))) == "12.5 GB"
                && NetworkUsageSampler.Total(512L << 20) == "512 MB" && NetworkUsageSampler.Total(512) == "512 B",
                "Cumulative totals keep three significant digits with fixed decimals so columns line up.");
            var since = new DateTimeOffset(2026, 10, 30, 16, 12, 0, TimeSpan.FromHours(8));
            Check(SystemUsagePopoverForm.TotalsSince(since, since.AddDays(13)) == since.ToLocalTime().ToString("M/d HH:mm", System.Globalization.CultureInfo.InvariantCulture),
                "The totals' start stamp drops the year inside the current year.");
            Check(SystemUsagePopoverForm.TotalsSince(since, since.AddYears(1)).StartsWith(since.ToLocalTime().Year + "/", StringComparison.Ordinal),
                "An older start stamp keeps its year.");
        }
        finally { Directory.Delete(directory, true); }
    }

    private static void SharedConversationRates(DateTimeOffset at)
    {
        var feed = new CodexLiveRateFeed(at,
            [new("a", "model", at.AddSeconds(-3), at.AddSeconds(-1), 60) { TurnId = "old" },
             new("b", "model", at.AddSeconds(-9), at.AddSeconds(-6), 90) { TurnId = "b" }],
            [new("a", "model", "tools", null, at) { TurnId = "new" },
             new("b", "model", "generating", at.AddSeconds(-2), at) { TurnId = "b" }], 0);
        var rate = new ObservedOutputRate().Observe(feed, at);
        CodexConversationTurn Turn(string session, string turn) => new(session, turn, "model", "high",
            at.AddSeconds(-10), at, 100, 10, false, true);
        var usage = new CodexTokenUsageSummary(100, 100, 2, at)
        { RecentTurns = [Turn("a", "old"), Turn("a", "new"), Turn("b", "b")], LiveOutputRate = rate };
        var view = CodexConversationView.Create(usage, new(), at);
        Check(rate.Total == 80 && view.Rows.Sum(row => row.LiveRate?.Total ?? 0) == rate.Total,
            "Total is the exact sum of conversation live values from one shared sample.");
        Check(view.Rows.Single(row => row.TurnId == "old").LiveRate is null
            && view.Rows.Single(row => row.TurnId == "new").LiveRate?.Measured == 30,
            "A dialogue window crossing a turn boundary is shown once on its latest row.");
        Check(view.Rows.Single(row => row.TurnId == "b").LiveRate?.Estimated == 20,
            "The per-conversation value exposes its estimated contribution.");
        Check(view.Rows.All(row => row.OutputTokensPerSecond == 10), "Adding live speed preserves whole-turn averages.");
        Check(CodexConversationView.Create(usage, new(Search: "missing"), at).Rows.Count == 0 && usage.LiveOutputRate.Total == 80,
            "Filtering does not change the global live sample or its sum.");
        Check(CodexConversationView.Create(usage, new(), at.AddSeconds(16)).Rows.All(row => row.LiveRate is null),
            "Expired per-conversation live values become unavailable with the global sample.");
        var stopped = new ObservedOutputRate().Observe(feed with
        { CapturedAt = at.AddSeconds(4), Sessions = feed.Sessions.Select(s => s with { Phase = "idle" }).ToArray() }, at.AddSeconds(4));
        Check(stopped.RecordedTotal == 60 && stopped.Conversations.All(row => row.Estimated == 0),
            "Ended dialogues retain their explicitly recorded averages while in-flight estimates stop.");
        var sorted = CodexConversationView.Create(usage, new(SortColumn: 10), at).Rows;
        Check(sorted[^1].TurnId == "old", "Live sorting leaves unavailable historical values last.");
        var text = NativeText.For("zh-CN");
        Check(text.CodexTurnLiveSpeed(view.Rows.Single(row => row.TurnId == "b")) == "30"
            && text.CodexTurnTooltip(view.Rows.Single(row => row.TurnId == "b")).Contains("估算 ≈20"),
            "Recorded row speed excludes its separately labelled estimate");
        Check(!System.Text.Json.JsonSerializer.Serialize(view.Rows[0]).Contains("LiveRate", StringComparison.OrdinalIgnoreCase),
            "Transient live speeds are never serialized into retained history.");
    }

    private static void AllRunningConversations(DateTimeOffset at)
    {
        var root = Directory.CreateTempSubdirectory("tokenbar-all-conversations-").FullName;
        try
        {
            var homes = new[] { Path.Combine(root, "home-a"), Path.Combine(root, "home-b") };
            var store = new AppSettingsStore(Path.Combine(root, "data"));
            Directory.CreateDirectory(store.DataDirectory);
            var settings = Path.Combine(store.DataDirectory, "settings.json");
            File.WriteAllText(settings, "preserve user settings");
            string Line(int seconds, string type, object payload) => JsonSerializer.Serialize(new
            { timestamp = at.AddSeconds(seconds).ToString("O"), type, payload }) + "\n";
            object Usage(long output, long total) => new { type = "token_count", info = new
            {
                total_token_usage = new { output_tokens = output, total_tokens = total, input_tokens = total - output, cached_input_tokens = 0 },
                last_token_usage = new { output_tokens = 90, total_tokens = 100, input_tokens = 10, cached_input_tokens = 0 },
            } };
            string Session(int index)
            {
                var date = index % 4 == 0 ? at.AddDays(-30) : at;
                var directory = Path.Combine(homes[index % 2], "sessions", date.ToString("yyyy/MM/dd"));
                Directory.CreateDirectory(directory);
                var path = Path.Combine(directory, $"rollout-00000000-0000-0000-0000-{index + 1:000000000000}.jsonl");
                var turn = $"turn-{index}";
                File.WriteAllText(path, Line(-5, "event_msg", Usage(100, 200))
                    + Line(-4, "event_msg", new { type = "task_started", turn_id = turn })
                    + Line(-4, "turn_context", new { turn_id = turn, model = "gpt-6.1-sol", effort = "high", service_tier = "standard" })
                    + Line(-3, "response_item", new { type = "reasoning" })
                    + Line(-1, "event_msg", Usage(190, 300))
                    + (index % 3 == 0 ? "" : Line(-1, "response_item", new { type = "function_call_output" })));
                return path;
            }
            var paths = Enumerable.Range(0, 48).Select(Session).ToList();
            var reader = new CodexConversationUsageReader();
            var turns = reader.Refresh([.. paths, paths[0]], at);
            Check(turns.Count + reader.PendingSessions == paths.Count, "The first pass discovers all distinct logs.");
            for (var pass = 0; reader.PendingSessions > 0 && pass < paths.Count; pass++)
                turns = reader.Refresh(paths, at);
            Check(reader.PendingSessions == 0, "Cold reads drain within the bounded number of passes.");
            var rate = new ObservedOutputRate().Observe(reader.LiveRateFeed, at);
            Check(turns.Count == 48 && rate.Sessions == 48 && rate.Generating == 32 && rate.Tools == 16,
                "Every generating and tool-running conversation is included beyond twelve, without duplicate paths.");
            Check(Math.Abs(rate.Measured - 1440) < .001 && Math.Abs(rate.Estimated - 320) < .001 && rate.Total == 1760,
                "Output from all 48 conversations contributes exactly once to the measured and estimated totals.");
            var scanned = reader.ScannedBytes;
            reader.Refresh(paths, at.AddMilliseconds(500));
            Check(reader.ScannedBytes == scanned, "Unchanged logs remain incremental with no session-count cap.");

            var duplicate = Path.Combine(homes[1], "sessions", at.ToString("yyyy/MM/dd"), Path.GetFileName(paths[0]));
            File.Copy(paths[0], duplicate);
            var ledger = new CodexTokenUsageLedger(store, () => homes);
            CodexTokenUsageSummary FinishScan(CodexTokenUsageSummary sample)
            {
                // Discovery must be complete immediately. The reader explicitly
                // defers cold parsing once its per-tick time or byte budget is spent.
                Check(sample.RecentTurns.Count + sample.PendingConversationCount == paths.Count,
                    $"Expected {paths.Count} distinct logs on discovery, got {sample.RecentTurns.Count} read and {sample.PendingConversationCount} pending.");
                for (var pass = 0; sample.PendingConversationCount > 0 && pass < paths.Count; pass++)
                    sample = ledger.RefreshConversations(at)!;
                Check(sample.PendingConversationCount == 0, "All discovered conversations must finish scanning.");
                return sample;
            }

            var initial = FinishScan(ledger.Refresh(at)!);
            var initialRate = new ObservedOutputRate().Observe(initial.LiveRateFeed, at);
            Check(initial.RecentTurns.Count == 48 && initialRate.Sessions == 48 && initialRate.Total == 1760,
                "Full refresh discovers all homes and old date folders and deduplicates copied sessions before summing.");
            var indexBefore = SHA256.HashData(File.ReadAllBytes(store.CodexTokenUsageIndexPath));
            paths.AddRange(Enumerable.Range(48, 24).Select(Session));
            var refreshed = FinishScan(ledger.RefreshConversations(at)!);
            var live = new ObservedOutputRate().Observe(refreshed.LiveRateFeed, at);
            var view = CodexConversationView.Create(refreshed with { LiveOutputRate = live }, new(), at);
            Check(refreshed.RecentTurns.Count == 72 && live.Sessions == 72 && live.Generating == 48 && live.Tools == 24,
                "Fast refresh discovers additional running conversations, including newly resumed old folders.");
            Check(live.Total == 2640 && Math.Abs(view.Rows.Sum(row => row.LiveRate?.Total ?? 0) - live.Total.Value) < .001,
                "All 72 conversation rows and the bar share the same complete output sum.");
            Check(refreshed.LocalTokens == initial.LocalTokens
                && indexBefore.SequenceEqual(SHA256.HashData(File.ReadAllBytes(store.CodexTokenUsageIndexPath)))
                && File.ReadAllText(settings) == "preserve user settings",
                "Fast live discovery leaves cumulative accounting and user settings unchanged.");
            foreach (var index in Enumerable.Range(0, 6))
                File.AppendAllText(paths[index], Line(1, "event_msg", new { type = "task_complete", turn_id = $"turn-{index}" }));
            var ended = ledger.RefreshConversations(at.AddSeconds(5))!;
            var endedRate = new ObservedOutputRate().Observe(ended.LiveRateFeed, at.AddSeconds(5));
            Check(endedRate.Generating == 44 && endedRate.Tools == 22
                && endedRate.Conversations.Where(row => Enumerable.Range(0, 6).Any(index => row.TurnId == $"turn-{index}")).All(row => row.Measured == 30 && row.Estimated == 0),
                "Completed conversations leave concurrency while their last response average stays explicitly historical.");
        }
        finally { Directory.Delete(root, recursive: true); }
    }

    private static void ReaderIntervals(DateTimeOffset at)
    {
        var directory = Path.Combine(Path.GetTempPath(), "tokenbar-response-fixture-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(directory);
        try
        {
            var path = Path.Combine(directory, "session-test.jsonl");
            string Line(int seconds, string type, object payload) => System.Text.Json.JsonSerializer.Serialize(new
            { timestamp = at.AddSeconds(seconds).ToString("O"), type, payload });
            object Usage(long output, long total) => new { type = "token_count", info = new {
                total_token_usage = new { output_tokens = output, total_tokens = total, input_tokens = total-output, cached_input_tokens = 0 },
                last_token_usage = new { output_tokens = 90, total_tokens = 100, input_tokens = 10, cached_input_tokens = 0 } } };
            File.WriteAllLines(path, [Line(-11, "event_msg", Usage(100, 200)),
                Line(-10, "event_msg", new { type = "task_started", turn_id = "turn" }),
                Line(-10, "turn_context", new { turn_id = "turn", model = "model" }),
                Line(-9, "response_item", new { type = "reasoning" }),
                Line(-1, "event_msg", Usage(190, 300))]);
            var reader = new CodexConversationUsageReader();
            reader.Refresh([path], at);
            var sample = reader.LiveRateFeed!.Responses.Single();
            Check(sample.Output == 90 && sample.Start == at.AddSeconds(-10) && sample.End == at.AddSeconds(-1),
                "The reader emits per-response counter deltas and log timestamps.");
            Check(sample.TurnId == "turn" && reader.LiveRateFeed.Sessions.Single().TurnId == "turn",
                "Response samples and live sessions bind to the same exact turn identity.");
            Check(reader.LiveRateFeed.Sessions.Single().Phase == "tools", "Completed response enters the tools phase.");
            File.AppendAllText(path, Line(0, "response_item", new { type = "function_call_output" }) + Environment.NewLine);
            reader.Refresh([path], at);
            Check(reader.LiveRateFeed!.Sessions.Single().Phase == "generating", "Tool output begins the next generation interval.");
            File.AppendAllText(path, Line(0, "event_msg", Usage(190, 300)) + Environment.NewLine);
            reader.Refresh([path], at.AddSeconds(1));
            Check(reader.LiveRateFeed!.Sessions.Single().Phase == "generating", "Duplicate counters cannot end active generation.");
            Check(reader.LiveRateFeed!.Responses.Count == 1, "Unchanged polling never duplicates responses.");
            File.AppendAllText(path, Line(1, "event_msg", new { type = "task_started", turn_id = "pending-first-usage" }) + Environment.NewLine
                + Line(1, "turn_context", new { turn_id = "pending-first-usage", model = "model" }) + Environment.NewLine);
            var pending = reader.Refresh([path], at.AddSeconds(3));
            var live = new ObservedOutputRate().Observe(reader.LiveRateFeed, at.AddSeconds(3));
            var projected = CodexConversationView.Create(new CodexTokenUsageSummary(0, 0, 1, at.AddSeconds(3))
                { RecentTurns = pending, LiveOutputRate = live }, new(), at.AddSeconds(3));
            Check(pending.Count == 1 && pending[0].TurnId == "pending-first-usage"
                && pending[0].OutputTokensPerSecond is null && pending[0].NewInputTokens is null,
                "A generating turn before its first usage record remains available without inventing measured metrics.");
            Check(live.Total > 0 && Math.Abs(projected.Rows.Sum(row => row.LiveRate?.Total ?? 0) - live.Total!.Value) < .000001,
                "First-response estimates appear on the latest conversation row and cannot disappear from the summed values.");
            File.AppendAllText(path, Line(4, "event_msg", Usage(280, 400)) + Environment.NewLine);
            var measured = reader.Refresh([path], at.AddSeconds(4)).Single();
            Check(measured.TurnId == "pending-first-usage" && measured.OutputTokens == 90
                && measured.NewInputTokens == 10 && measured.OutputTokensPerSecond == 30,
                "The first usage replaces unknown metrics on the same turn without duplicating or losing its output.");
            File.AppendAllText(path, Line(5, "event_msg", new { type = "task_started", turn_id = "empty-terminal" }) + Environment.NewLine
                + Line(6, "event_msg", new { type = "task_complete", turn_id = "empty-terminal" }) + Environment.NewLine);
            var empty = reader.Refresh([path], at.AddSeconds(6)).Single();
            Check(!empty.HasRecordedUsage && empty.OutputTokensPerSecond is null && empty.NewInputTokens is null,
                "A terminal turn with no usage cannot manufacture measured metrics.");
            live = new ObservedOutputRate().Observe(reader.LiveRateFeed, at.AddSeconds(6));
            projected = CodexConversationView.Create(new CodexTokenUsageSummary(0, 0, 1, at.AddSeconds(6))
                { RecentTurns = [empty], LiveOutputRate = live }, new(), at.AddSeconds(6));
            Check(live.Total > 0 && Math.Abs(projected.Rows.Sum(row => row.LiveRate?.Total ?? 0) - live.Total!.Value) < .000001,
                "A usage-free terminal turn still displays the dialogue's remaining three-second output tail exactly once.");
            var home = Path.Combine(directory, "home");
            Directory.CreateDirectory(Path.Combine(home, "sessions"));
            File.Copy(path, Path.Combine(home, "sessions", "fixture.jsonl"));
            var ledger = new CodexTokenUsageLedger(new AppSettingsStore(Path.Combine(directory, "data")), () => [home]);
            var saved = ledger.Refresh(at.AddSeconds(6))!;
            Check(saved.RecentTurns.Single().HasRecordedUsage == false && saved.ConversationHistory.Count == 0,
                "Usage-free identity rows remain transient and are never added to durable measured history.");
        }
        finally { Directory.Delete(directory, true); }
    }

    private static void CodexSessionInstanceMapping(DateTimeOffset at)
    {
        var directory = Path.Combine(Path.GetTempPath(), "tokenbar-instance-map-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(directory);
        try
        {
            var defaultHome = Path.Combine(directory, "default-codex");
            var instOneHome = Path.Combine(directory, "instances", "codex", "inst-1");
            var instTwoHome = Path.Combine(directory, "instances", "codex", "inst-2");
            Directory.CreateDirectory(Path.Combine(defaultHome, "sessions", "2026", "11", "13"));
            Directory.CreateDirectory(Path.Combine(instOneHome, "sessions", "2026", "11", "13"));
            Directory.CreateDirectory(instTwoHome);
            var storePath = Path.Combine(directory, "codex_instances.json");
            File.WriteAllText(storePath, JsonSerializer.Serialize(new
            {
                defaultSettings = new { bindAccountId = "acc-two" },
                instances = new object[]
                {
                    new { id = "i1", userDataDir = instOneHome, bindAccountId = "acc-one" },
                    new { id = "i2", userDataDir = instTwoHome, bindAccountId = "acc-one" },
                },
            }));
            var map = CockpitCodexInstanceActivity.ReadHomeAccountIds(directory, defaultHome);
            Check(map[CockpitCodexInstanceActivity.NormalizeDirectory(defaultHome)!] == "acc-two"
                && map[CockpitCodexInstanceActivity.NormalizeDirectory(instOneHome)!] == "acc-one"
                && map[CockpitCodexInstanceActivity.NormalizeDirectory(instTwoHome)!] == "acc-one",
                "Cockpit instance store maps default and isolated Codex homes to their bound account IDs.");

            var sessionOne = Path.Combine(instOneHome, "sessions", "2026", "11", "13", "rollout-2026-11-13T10-00-00-019a0000-0000-7000-8000-000000000001.jsonl");
            var sessionTwo = Path.Combine(defaultHome, "sessions", "2026", "11", "13", "rollout-2026-11-13T10-00-00-019a0000-0000-7000-8000-000000000002.jsonl");
            Check(CodexConversationUsageReader.SessionCodexHome(sessionOne) == instOneHome
                && CodexConversationUsageReader.SessionCodexHome(sessionTwo) == defaultHome,
                "SessionCodexHome extracts the owning Codex home root from nested rollout paths.");

            var cardKeyOne = CodexQuotaService.StableCardKey("acc-one");
            var cardKeyTwo = CodexQuotaService.StableCardKey("acc-two");
            var quota = new QuotaSnapshot(
                [
                    new QuotaCard(cardKeyOne, ProviderKind.Codex, "Codex · 1", "pro", "#10a37f", true,
                        [new QuotaWindow("5h", 81, at.AddHours(2), TimeSpan.FromHours(5))]),
                    new QuotaCard(cardKeyTwo, ProviderKind.Codex, "Codex · 2", "pro", "#10a37f", true,
                        [new QuotaWindow("5h", 46, at.AddHours(2), TimeSpan.FromHours(5))]),
                ],
                [new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current)],
                at)
            {
                CodexAccounts =
                [
                    new CodexAccountQuota("acc-one", [new QuotaWindow("5h", 81, at.AddHours(2), TimeSpan.FromHours(5))], at)
                    { CardKey = cardKeyOne },
                    new CodexAccountQuota("acc-two", [new QuotaWindow("5h", 46, at.AddHours(2), TimeSpan.FromHours(5))], at)
                    { CardKey = cardKeyTwo },
                ],
            };
            var turns = new[]
            {
                new CodexConversationTurn("019a0000-0000-7000-8000-000000000001", "t1", "gpt-5.5", "high", at.AddSeconds(-10), at, 100, 10, false, true)
                { CodexHome = instOneHome },
                new CodexConversationTurn("019a0000-0000-7000-8000-000000000002", "t2", "gpt-5.5", "medium", at.AddSeconds(-10), at, 100, 10, false, true)
                { CodexHome = defaultHome },
            };
            var attached = CodexConversationDisplay.AttachInstances(turns, quota, map);
            Check(attached[0].InstanceLabel == "Codex · 1" && attached[0].InstanceNumber == 1
                && attached[0].InstanceRemainingPercent is { } rem1 && Math.Abs(rem1 - 19) < .001,
                "First instance turn resolves to taskbar ring Codex · 1 with 19% remaining.");
            Check(attached[1].InstanceLabel == "Codex · 2" && attached[1].InstanceNumber == 2
                && attached[1].InstanceRemainingPercent is { } rem2 && Math.Abs(rem2 - 54) < .001,
                "Default home turn resolves to taskbar ring Codex · 2 with 54% remaining.");
            var three = CodexConversationDisplay.AttachInstances([.. turns,
                turns[0] with { SessionId = "third-session", CodexHome = instTwoHome }], quota, map,
                [instOneHome, defaultHome, instTwoHome]);
            Check(three[2].InstanceNumber == 3 && three[2].InstanceAccountNumber == 1
                && three[2].InstanceRemainingPercent == three[0].InstanceRemainingPercent,
                "The third registered home retains instance 3 while sharing only account 1's quota");

            var fallbackCockpit = Path.Combine(directory, "empty-cockpit");
            var fallbackDefault = Path.Combine(directory, "fallback-codex");
            Directory.CreateDirectory(fallbackCockpit);
            Directory.CreateDirectory(fallbackDefault);
            File.WriteAllText(Path.Combine(fallbackDefault, "auth.json"),
                JsonSerializer.Serialize(new { tokens = new { account_id = "raw-chatgpt-acc" } }));
            var fallbackMap = CockpitCodexInstanceActivity.ReadHomeAccountIds(fallbackCockpit, fallbackDefault);
            Check(fallbackMap[CockpitCodexInstanceActivity.NormalizeDirectory(fallbackDefault)!] == "raw-chatgpt-acc",
                "Default Codex home falls back to auth.json account_id when codex_instances.json is absent.");
            var strategyQuota = new QuotaSnapshot(
                quota.Cards,
                quota.Health,
                at)
            {
                CodexAccounts =
                [
                    new CodexAccountQuota("cockpit-uuid-2", [new QuotaWindow("5h", 46, at.AddHours(2), TimeSpan.FromHours(5))], at)
                    {
                        CardKey = cardKeyTwo,
                        QuotaIdentity = CodexQuotaService.StableCardKey("strategy:raw-chatgpt-acc"),
                    },
                ],
            };
            var fallbackAttached = CodexConversationDisplay.AttachInstances(
                [turns[1] with { CodexHome = fallbackDefault, InstanceLabel = null, InstanceNumber = 0, InstanceRemainingPercent = null }],
                strategyQuota,
                fallbackMap);
            Check(fallbackAttached[0].InstanceLabel == "Codex · 2" && fallbackAttached[0].InstanceNumber == 2
                && fallbackAttached[0].InstanceRemainingPercent is { } remFallback && Math.Abs(remFallback - 54) < .001,
                "Default home raw ChatGPT account_id resolves via QuotaIdentity to its taskbar ring.");
        }
        finally { Directory.Delete(directory, true); }
    }
    private static void Check(bool condition, string message) { if (!condition) throw new InvalidOperationException(message); }
}
