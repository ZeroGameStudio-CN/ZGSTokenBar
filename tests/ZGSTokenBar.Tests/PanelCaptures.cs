using System.Drawing;
using System.Drawing.Imaging;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

/// <summary>
/// Offscreen renders of the panels reviewed for layout (tok/s, system, Antigravity and Grok hovers)
/// with realistic, fully populated fixtures: <c>--panel-captures &lt;dir&gt;</c>.
/// </summary>
internal static class PanelCaptures
{
    internal static void Run(string directory)
    {
        Directory.CreateDirectory(directory);
        var at = DateTimeOffset.UtcNow;
        var snapshot = Snapshot(at);
        var hourly = Enumerable.Range(0, 24).Select(hour => (long)(40_000_000 + 60_000_000 * Math.Abs(Math.Sin(hour / 3.0)) + hour * 2_000_000)).ToArray();
        CodexConversationTurn Turn(int index, string title, string model, string effort, long output, double elapsed, double measured, double estimated, double? firstToken = null, long? input = null, long? cached = null, bool completed = false, int instance = 1, double remaining = 54) =>
            new($"session-{index:0000}", $"turn-{index}", model, effort, at.AddSeconds(-elapsed), at, output, elapsed, completed, true)
            {
                Title = title,
                LiveRate = measured + estimated > 0 ? new ConversationOutputRate($"session-{index:0000}", $"turn-{index}", measured, estimated) : null,
                FirstTokenSeconds = firstToken,
                InputTokens = input,
                CachedInputTokens = cached,
                InstanceLabel = $"Codex · {instance}",
                InstanceNumber = instance,
                InstanceRemainingPercent = remaining,
            };
        var turns = new[]
        {
            Turn(1, "重构 Glass dock 渲染与图标缓存", "gpt-5.5", "high", 18_420, 312, 61.4, 0, 1.2, 82_000, 74_000, instance: 2, remaining: 54),
            new CodexConversationTurn("agy-conv-0001", "turn-agy-1", "gemini-4-neon-xhigh", null, at.AddSeconds(-42), at, 1_820, 42, false, false)
            {
                ProviderId = ExternalProviderTokenLedger.AntigravityProviderId,
                InstanceLabel = "AGY",
                Title = "排查 Antigravity 账号显示与活跃会话",
                InputTokens = 28_000,
                CachedInputTokens = 24_500,
                InstanceRemainingPercent = 80,
                LiveRate = new ConversationOutputRate("agy-conv-0001", "turn-agy-1", 24.5, 0)
                {
                    RecordedAt = at,
                    ProviderId = ExternalProviderTokenLedger.AntigravityProviderId,
                },
            },
            new CodexConversationTurn("grok-conv-0002", "turn-grok-1", "grok-4.7", "high", at.AddSeconds(-30), at, 960, 30, false, false)
            {
                ProviderId = ExternalProviderTokenLedger.GrokProviderId,
                InstanceLabel = "Grok",
                Title = "检查 Grok CLI 会话状态聚合",
                InputTokens = 14_000,
                CachedInputTokens = 10_200,
                InstanceRemainingPercent = 19,
                LiveRate = new ConversationOutputRate("grok-conv-0002", "turn-grok-1", 12.8, 0)
                {
                    RecordedAt = at,
                    ProviderId = ExternalProviderTokenLedger.GrokProviderId,
                },
            },
            new CodexConversationTurn("claude-conv-0003", "turn-claude-1", "claude-opus-5-5", "high", at.AddSeconds(-65), at, 1_150, 65, false, false)
            {
                ProviderId = ExternalProviderTokenLedger.ClaudeProviderId,
                InstanceLabel = "Claude",
                Title = "验证 Claude Code 本地日志增量解析",
                InputTokens = 18_000,
                CachedInputTokens = 14_400,
                InstanceRemainingPercent = 68,
                LiveRate = new ConversationOutputRate("claude-conv-0003", "turn-claude-1", 8.4, 0)
                {
                    RecordedAt = at,
                    ProviderId = ExternalProviderTokenLedger.ClaudeProviderId,
                },
            },
            Turn(2, "Fix provider refresh cadence", "gpt-5.5", "medium", 7_210, 95, 0, 38.2, null, 21_000, 4_200, instance: 1, remaining: 19),
            Turn(3, "ZOS-1088 进入戰鬥後無法看到白色提示", "gpt-5.5", "high", 12_400, 180, 0, 37.4, 0.8, 44_000, 39_600, instance: 2, remaining: 54),
            Turn(4, "查找 DreamFX 的 Unity 版本与迁移路径", "gpt-5.5", "medium", 6_800, 140, 21.6, 0, 2.4, 15_000, 0, instance: 1, remaining: 19),
            Turn(5, "推进 gd 关卡导出与校验流水线", "gpt-5.5", "medium", 9_100, 220, 0, 36.6, 1.6, 25_000, 20_000, instance: 2, remaining: 54),
            Turn(6, "zgs-ops-workflow · b7b019d4 重试策略", "gpt-5.5", "low", 3_400, 60, 13.1, 0, null, 8_000, 7_500, instance: 1, remaining: 19),
            Turn(7, "立绘精细拆分与离线动作烘焙", "gpt-5.5", "high", 22_000, 410, 9.4, 0, 3.1, 120_000, 110_000, instance: 2, remaining: 54),
        };
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            var text = NativeText.For(locale);
            var theme = QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette);
            var today = DateOnly.FromDateTime(new DateTime(2026, 11, 13));
            var daily = ActivityFixture(today, TokenActivityGrain.Daily);
            var weekly = daily with { Grain = TokenActivityGrain.Weekly };
            var breakdown = new ProviderTokenBreakdown(new Dictionary<TokenBreakdownPeriod, IReadOnlyList<ProviderTokenShare>>
            {
                [TokenBreakdownPeriod.Today] =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 1_640_000_000, 89.1) { CacheHitPercent = 98.8, InputTokens = 1_620_000_000, CacheReadTokens = 1_600_560_000 },
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 120_000_000, 6.5) { CacheHitPercent = 85.4, InputTokens = 116_000_000, CacheReadTokens = 99_064_000 },
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 80_000_000, 4.4) { CacheHitPercent = 89.0, InputTokens = 78_000_000, CacheReadTokens = 69_420_000 },
                ],
                [TokenBreakdownPeriod.Week] =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 9_120_000_000, 82.9) { CacheHitPercent = 98.7, InputTokens = 9_000_000_000, CacheReadTokens = 8_883_000_000 },
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 1_040_000_000, 9.5) { CacheHitPercent = 88.2, InputTokens = 1_020_000_000, CacheReadTokens = 899_640_000 },
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 610_000_000, 5.5) { CacheHitPercent = 86.1, InputTokens = 595_000_000, CacheReadTokens = 512_295_000 },
                    new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 230_000_000, 2.1) { CacheHitPercent = 91.4, InputTokens = 224_000_000, CacheReadTokens = 204_736_000, CacheWriteTokens = 11_500_000 },
                ],
                [TokenBreakdownPeriod.ThirtyDays] =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 42_500_000_000, 94.4) { CacheHitPercent = 98.4, InputTokens = 42_000_000_000, CacheReadTokens = 41_328_000_000 },
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 1_400_000_000, 3.1) { CacheHitPercent = 87.9, InputTokens = 1_380_000_000, CacheReadTokens = 1_213_020_000 },
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 780_000_000, 1.7) { CacheHitPercent = 86.8, InputTokens = 760_000_000, CacheReadTokens = 659_680_000 },
                    new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 350_000_000, 0.8) { CacheHitPercent = 92.1, InputTokens = 342_000_000, CacheReadTokens = 314_982_000, CacheWriteTokens = 16_000_000 },
                ],
                [TokenBreakdownPeriod.AllTime] =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 880_000_000_000, 99.94) { CacheHitPercent = 98.2, InputTokens = 870_000_000_000, CacheReadTokens = 854_340_000_000 },
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 320_000_000, 0.04) { CacheHitPercent = 87.5, InputTokens = 310_000_000, CacheReadTokens = 271_250_000 },
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 128_000_000, 0.014) { CacheHitPercent = 86.5, InputTokens = 124_000_000, CacheReadTokens = 107_260_000 },
                    new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 52_000_000, 0.006) { CacheHitPercent = 91.8, InputTokens = 50_000_000, CacheReadTokens = 45_900_000, CacheWriteTokens = 2_400_000 },
                ],
            });
            var rateContent = new SystemUsagePopoverContent(snapshot, false, true)
            {
                TodayTokens = 1_840_000_000,
                HourlyTokens = hourly,
                Cache = new TokenCacheStats(1_800_000_000, 18_000_000, 99.0, 98.4),
                Activity = daily,
                ProviderBreakdown = breakdown,
            };
            Save(directory, $"panel-rates-{locale}.png", popover => popover.RenderForTest(rateContent, text, theme, 144));
            Save(directory, $"panel-rates-sessions-{locale}.png", popover => popover.RenderForTest(rateContent with { Conversations = turns }, text, theme, 144));
            var scrollableTurns = turns.Concat(Enumerable.Range(8, 11).Select(index =>
                Turn(index, $"并发构建与验收任务 #{index}", "gpt-5.5", index % 2 == 0 ? "high" : "medium",
                    4_200 + index * 300, 90 + index * 5, Math.Max(4.2, 22.0 - index * 1.1), 0, null,
                    12_000 + index * 1_500, 10_800 + index * 1_400, instance: index % 2 == 0 ? 2 : 1, remaining: index % 2 == 0 ? 54 : 19)))
                .ToArray();
            Save(directory, $"panel-rates-sessions-scroll-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144)) { }
                popover.SetSessionScrollIndexForAcceptance(popover.MaxSessionScrollIndexForAcceptance);
                return popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-models-hover-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144)) { }
                var badge = popover.ModelSummaryBadgeBoundsForAcceptance;
                popover.UpdateHoverAtLogicalPoint(new PointF(badge.X + badge.Width / 2f, badge.Y + badge.Height / 2f));
                return popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-model-chip-gpt-hover-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144)) { }
                var chip = popover.ModelChipBoundsForAcceptance.First(c => string.Equals(c.ModelKey, "gpt-5.5", StringComparison.OrdinalIgnoreCase));
                popover.UpdateHoverAtLogicalPoint(new PointF(chip.Bounds.X + chip.Bounds.Width / 2f, chip.Bounds.Y + chip.Bounds.Height / 2f));
                return popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-model-chip-agy-hover-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144)) { }
                var chip = popover.ModelChipBoundsForAcceptance.First(c => string.Equals(c.ModelKey, "gemini-4-neon-xhigh", StringComparison.OrdinalIgnoreCase));
                popover.UpdateHoverAtLogicalPoint(new PointF(chip.Bounds.X + chip.Bounds.Width / 2f, chip.Bounds.Y + chip.Bounds.Height / 2f));
                return popover.RenderForTest(rateContent with { Conversations = scrollableTurns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-codex-scoped-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = turns }, text, theme, 144)) { }
                var codexPill = popover.ScopePillBoundsForAcceptance.FirstOrDefault(p => p.ProviderId == ExternalProviderTokenLedger.CodexProviderId);
                if (codexPill.Bounds.Width > 0)
                    popover.SelectProviderScopeAtLogicalPoint(new PointF(codexPill.Bounds.X + 4f, codexPill.Bounds.Y + 4f));
                return popover.RenderForTest(rateContent with { Conversations = turns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-activity-daily-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = turns }, text, theme, 144)) { }
                popover.UpdateHoverAtLogicalPoint(new PointF(214, 246));
                return popover.RenderForTest(rateContent with { Conversations = turns }, text, theme, 144);
            });
            Save(directory, $"panel-rates-activity-weekly-{locale}.png", popover =>
            {
                using (popover.RenderForTest(rateContent with { Conversations = turns, Activity = weekly }, text, theme, 144)) { }
                popover.UpdateHoverAtLogicalPoint(new PointF(214, 246));
                return popover.RenderForTest(rateContent with { Conversations = turns, Activity = weekly }, text, theme, 144);
            });
            Save(directory, $"panel-system-{locale}.png", popover => popover.RenderForTest(new SystemUsagePopoverContent(snapshot, false), text, theme, 144));
        }

        var antigravity = UsageProviderEngine.Snapshot(UsageProviderRegistry.All.First(p => p.Definition.Id == UsageProviderIds.Antigravity).Definition,
        [
            new UsageAccountSnapshot("agy-cli", "someone@example.com", null, "agy-cli",
            [
                new UsageWindow("argon-7d", "Argon · 7d", 20, at.AddDays(6), TimeSpan.FromDays(7)) { Highlighted = true },
                new UsageWindow("gemini-5h", "Gemini · 5h", 1, at.AddHours(3), TimeSpan.FromHours(5)),
                new UsageWindow("gemini-7d", "Gemini · 7d", 1, at.AddDays(4), TimeSpan.FromDays(7)),
                new UsageWindow("claude-7d", "Claude/GPT · 7d", 96.4, at.AddDays(4), TimeSpan.FromDays(7)),
                new UsageWindow("claude-5h", "Claude/GPT · 5h", 0, at.AddHours(4), TimeSpan.FromHours(5)),
            ], null, null, [], UsageFreshness.Current, at, null)
            {
                // Claude/GPT · 7d is nearly exhausted while the bar shows Argon: kept as the provider warning state.
                Warning = true,
            },
        ]);
        var grok = UsageProviderEngine.Snapshot(UsageProviderRegistry.All.First(p => p.Definition.Id == UsageProviderIds.Grok).Definition,
        [
            new UsageAccountSnapshot("grok-account", "user@example.test", "SuperGrok Heavy", "billing",
                [new UsageWindow("credits", "Weekly", 81, at.AddDays(6.5), TimeSpan.FromDays(7))],
                null, null, [], UsageFreshness.Current, at, null)
            {
                Period = new UsageSubscriptionPeriod(at.AddDays(-2), at.AddDays(5), "billing", "fixture"),
            },
        ]);
        var codex = new QuotaSnapshot(
            [
                new QuotaCard("codex", ProviderKind.Codex, "Codex", "pro", "#10a37f", true,
                [
                    new QuotaWindow("5h", 22, at.AddHours(2), TimeSpan.FromHours(5)),
                    new QuotaWindow("7d", 62.4, at.AddDays(1.5), TimeSpan.FromDays(7)),
                ]),
            ],
            [new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current)],
            at);
        BarForm Bar(QuotaSnapshot quota, params UsageProviderSnapshot[] providers) => BarAt(144, quota, providers);
        BarForm BarAt(int dpi, QuotaSnapshot quota, params UsageProviderSnapshot[] providers)
        {
            var form = new BarForm(new AppSettings { Locale = "zh-CN", UseTaskbarRings = true, EnableAnimations = false },
                quota, renderOnly: true, renderDpi: dpi);
            form.SetUsageBoard(new UsageBoard(providers));
            form.SetPluginMiniCards(providers.Select(provider => new PluginMiniCardView(provider.ProviderId, provider.DisplayName,
                UsageProjection.MiniCard(provider, true), new Dictionary<string, string>(StringComparer.Ordinal))).ToArray());
            return form;
        }
        void Hover(BarForm form, string providerId, string name)
        {
            using var bitmap = form.RenderGlassRingPopoverForAcceptance(providerId, 144, at);
            if (bitmap is null) { Console.WriteLine($"no hover for {providerId}"); return; }
            var path = Path.Combine(directory, $"panel-hover-{name}.png");
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine(path);
        }
        foreach (var provider in new[] { antigravity, grok })
        {
            using var form = Bar(QuotaSnapshot.Empty(at), provider);
            Hover(form, provider.ProviderId, provider.DisplayName.ToLowerInvariant());
        }
        using (var form = Bar(codex))
            Hover(form, UsageProviderIds.Codex, "codex");

        // Collapsed bar (offscreen) with amber (Codex 37%), green (Antigravity 80%) and red (Grok 19%)
        // rings, each carrying its pace tick, at 1x / 1.5x / 2x / 3x.
        foreach (var dpi in new[] { 96, 144, 192, 288 })
        {
            using var bar = BarAt(dpi, codex, antigravity, grok);
            bar.CreateControl();
            using var bitmap = new Bitmap(bar.ClientSize.Width, bar.ClientSize.Height, PixelFormat.Format32bppPArgb);
            bar.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var path = Path.Combine(directory, $"panel-bar-collapsed-{dpi}dpi.png");
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine(path);
        }

        RouterModuleTests.CaptureMonitor(directory);
    }

    internal static TokenActivityView ActivityFixture(DateOnly today, TokenActivityGrain grain)
    {
        var byDay = new Dictionary<DateOnly, long>();
        var start = TokenActivityCalendar.StartMonday(today, TokenActivityView.DefaultWeekCount);
        for (var i = 0; i < TokenActivityView.DefaultWeekCount * 7; i++)
        {
            var date = start.AddDays(i);
            if (date > today) break;
            var weekend = date.DayOfWeek is DayOfWeek.Saturday or DayOfWeek.Sunday;
            var wave = 0.55 + 0.45 * Math.Sin(i / 5.5);
            var spike = i % 11 == 0 ? 1.8 : 1;
            var tokens = i % 17 == 3 ? 0 : (long)((weekend ? 80_000_000d : 420_000_000d) * wave * spike);
            byDay[date] = tokens;
        }
        return TokenActivityCalendar.FromDailyTotals(byDay, today, 743_000_000_000, grain: grain);
    }

    private static SystemUsageSnapshot Snapshot(DateTimeOffset at) =>
        new SystemUsageSnapshot(34, 32UL << 30, 32UL << 30, 64UL << 30, 12, "3D", 2, 16, at)
        {
            NetworkReceiveBytesPerSecond = 12.5 * 1024 * 1024, NetworkSendBytesPerSecond = 128 * 1024, NetworkInterfaces = 1,
            NetworkHistory = new(at.AddDays(-13).AddHours(-1), 1_352_400_000_000, 1_539_300_000_000, at, false),
            LiveRate = new LiveOutputRate(at, 198.2, 178.2, 20, 2, 1, 7, 0)
            {
                RecordedAt = at,
                ProviderRates =
                [
                    new(ExternalProviderTokenLedger.CodexProviderId, "Codex", 132.5, 20, 74.35),
                    new(ExternalProviderTokenLedger.AntigravityProviderId, "AGY", 24.5, 0, 13.75),
                    new(ExternalProviderTokenLedger.GrokProviderId, "Grok", 12.8, 0, 7.18),
                    new(ExternalProviderTokenLedger.ClaudeProviderId, "Claude", 8.4, 0, 4.71),
                ],
            },
            ObservedOutputTokensPerSecond = 178.2,
            OutputRateCapturedAt = at,
            CumulativeTokens = 735_400_000_000,
            TopProcesses =
            [
                new("Memory Compression", 1, 0, 15_800_000_000, 0),
                new("Unity", 10, 3, 15_100_000_000, 0),
                new("dotnet", 13, 0, 4_800_000_000, 0),
                new("ChatGPT", 27, 0, 3_300_000_000, .5),
                new("dwm", 1, .5, 64 * 1_048_576, 3),
            ],
        };

    private static void Save(string directory, string name, Func<SystemUsagePopoverForm, Bitmap> render)
    {
        using var popover = new SystemUsagePopoverForm();
        using var bitmap = render(popover);
        var path = Path.Combine(directory, name);
        bitmap.Save(path, ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }
}
