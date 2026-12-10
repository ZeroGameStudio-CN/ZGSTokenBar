using System.Drawing;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.Tests;

/// <summary>
/// Executable C# contract tests covering layout math, formatting, palette/token invariants,
/// localization catalog, and popover/placement behavior migrated from brittle source-regex tests.
/// </summary>
internal static class ContractBehaviorTests
{
    internal static void Run()
    {
        TestTaskbarMiniLayoutAndFormatting();
        TestBackgroundPaletteAndDarkTokens();
        TestProviderDescriptorsAndPlanBadges();
        TestBilingualCatalogAndLocaleNormalization();
        TestPopoverGeometryAndWindowChrome();
        TestTaskbarPlacementTrackAndFullscreenMath();
    }

    private static void TestTaskbarMiniLayoutAndFormatting()
    {
        Check(TaskbarMiniLayoutMath.Height == 44, "Mini height stays 44 logical px.");
        Check(TaskbarMiniLayoutMath.CardWidth == 144, "Mini default card width stays 144 logical px.");
        Check(TaskbarMiniLayoutMath.ServiceCardWidth == 104, "Mini service card width stays 104 logical px.");
        Check(TaskbarMiniLayoutMath.CollapsedCardWidth == 34, "Collapsed card width stays 34 logical px.");
        Check(TaskbarMiniLayoutMath.ProviderCollapseHandleWidth == 9, "Collapse handle width stays 9 logical px.");
        Check(TaskbarMiniLayoutMath.ControlsWidth == 24, "Controls width stays 24 logical px.");
        Check(TaskbarMiniLayoutMath.SystemUsageContentWidth == TaskbarMiniLayoutMath.MinimumAreaContentWidth,
            "System usage content width matches minimum area content width.");
        Check(TaskbarMiniLayoutMath.CardGap == 3 && TaskbarMiniLayoutMath.ControlGap == 4
            && TaskbarMiniLayoutMath.ModuleGap == 4 && TaskbarMiniLayoutMath.OuterPadding == 6,
            "Mini spacing tokens stay consistent.");
        Check(MiniAreaIds.SystemMetrics == "zgstokenbar.metrics.system", "System metrics area ID is stable.");

        var now = new DateTimeOffset(2026, 12, 10, 12, 0, 0, TimeSpan.Zero);
        Check(QuotaDisplayFormatting.FormatWindowShort(new QuotaWindow("1w", 25, now.AddDays(3), TimeSpan.FromDays(7))) == "7d"
            && QuotaDisplayFormatting.FormatWindowShort(new QuotaWindow("week", 25, now.AddDays(3), TimeSpan.FromDays(7))) == "7d",
            "Weekly quota window labels normalize to 7d.");

        var formatted = QuotaDisplayFormatting.FormatResetShort(now.AddDays(2).AddHours(5), now);
        Check(formatted == "2d5h", $"Multi-day short reset formats as 2d5h (got '{formatted}').");

        var real = new QuotaWindow("5h", 40, now.AddHours(3), TimeSpan.FromHours(5));
        var empty = new QuotaWindow("7d", null, null, TimeSpan.FromDays(7));
        var visible = TaskbarMiniLayoutMath.VisibleWindows([real, empty]);
        Check(visible.Count == 1 && visible[0].Label == "5h",
            "VisibleWindows prefers windows with real quota data.");
        var unavailableOnly = TaskbarMiniLayoutMath.VisibleWindows([empty]);
        Check(unavailableOnly.Count == 1 && unavailableOnly[0].Label == "7d",
            "VisibleWindows retains labels when every window is unavailable.");

        Check(AiGatewayBalanceFormatting.CompactAmount(null) == "—"
            && AiGatewayBalanceFormatting.CompactAmount(8.5m) == "¥8.5"
            && AiGatewayBalanceFormatting.CompactAmount(12m) == "¥12"
            && AiGatewayBalanceFormatting.CompactAmount(1500m) == "¥1.5K",
            "Balance compact formatting renders unavailable, single-digit, integer and K amounts cleanly.");
    }

    private static void TestBackgroundPaletteAndDarkTokens()
    {
        Check(AppSettings.DefaultBackgroundPalette == "midnight", "Default background palette is midnight.");
        foreach (var id in new[] { "midnight", "graphite", "navy", "plum" })
        {
            Check(AppSettings.NormalizeBackgroundPalette(id) == id, $"Palette '{id}' normalizes to itself.");
        }
        Check(AppSettings.NormalizeBackgroundPalette("unknown-theme") == "midnight",
            "Unknown palette falls back to midnight.");

        Check(QuotaBackgroundPalette.All.Count >= 4, "All four background palettes are registered.");
        var midnight = QuotaBackgroundPalette.Resolve("midnight");
        Check(midnight.Outer == Color.FromArgb(7, 7, 7)
            && midnight.ProviderGroup == Color.FromArgb(15, 15, 15)
            && midnight.QuotaGroup == Color.FromArgb(25, 25, 25)
            && midnight.Popover == Color.FromArgb(12, 12, 12),
            "Midnight four-level opaque palette matches design tokens.");
        var graphite = QuotaBackgroundPalette.Resolve("graphite");
        Check(graphite.Outer == Color.FromArgb(8, 9, 11)
            && graphite.ProviderGroup == Color.FromArgb(18, 19, 22)
            && graphite.QuotaGroup == Color.FromArgb(27, 28, 31)
            && graphite.Popover == Color.FromArgb(16, 17, 20),
            "Graphite four-level opaque palette matches design tokens.");
        foreach (var theme in QuotaBackgroundPalette.All)
        {
            Check(theme.Outer.A == 255 && theme.ProviderGroup.A == 255
                && theme.QuotaGroup.A == 255 && theme.Popover.A == 255,
                $"Palette '{theme.Id}' surfaces are fully opaque.");
        }

        Check(UiTokens.WindowContent == Color.FromArgb(24, 24, 28)
            && UiTokens.WindowSidebar == Color.FromArgb(18, 18, 20)
            && UiTokens.WindowBorder == Color.FromArgb(44, 44, 49),
            "Settings dark surface tokens stay anchored.");

        var defaults = new AppSettings();
        Check(defaults.TaskbarDocked, "Mini defaults to taskbar docked.");
        Check(defaults.Locale == "zh-CN", "Default locale is zh-CN.");
        Check(PlacementKey.IsMonitor("monitor-v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
            && PlacementKey.IsTopology("topology-v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
            && !PlacementKey.IsMonitor("invalid"),
            "PlacementKey validates monitor and topology hash prefixes.");
    }

    private static void TestProviderDescriptorsAndPlanBadges()
    {
        var claudeProcesses = ProviderCatalog.Find(UsageProviderIds.Claude)!.ActivityProcessNames;
        var codexProcesses = ProviderCatalog.Find(UsageProviderIds.Codex)!.ActivityProcessNames;
        Check(claudeProcesses.Contains("claude") && claudeProcesses.Contains("claude-code") && claudeProcesses.Contains("claude_desktop"),
            "Claude activity descriptor includes expected process names.");
        Check(codexProcesses.Contains("chatgpt") && codexProcesses.Contains("codex") && codexProcesses.Contains("codex-cli"),
            "Codex activity descriptor includes expected process names.");

        Check(CodexPlanNormalization.Normalize("apikey") == "api_key"
            && CodexPlanNormalization.Normalize("chatgptpro") == "pro",
            "Codex plan normalization maps apikey and chatgptpro.");
        var masked = CodexAccountFormatting.MaskEmail("alice.smith@example.com");
        Check(masked is not null && !masked.Contains("alice.smith", StringComparison.Ordinal)
            && masked.Contains('@'),
            $"MaskEmail conceals local part while keeping domain (got '{masked}').");

        foreach (var label in new[] { "PLUS", "PRO", "FREE", "API KEY" })
        {
            Check(PlanBadgePresentation.TryGetStyle(label, out var style)
                && style.Text.A > 0 && PlanBadgePresentation.Width(label) > 0,
                $"PlanBadgePresentation provides a valid style and width for '{label}'.");
        }
    }

    private static void TestBilingualCatalogAndLocaleNormalization()
    {
        var zh = NativeText.For("zh-CN");
        var en = NativeText.For("en");
        Check(zh.IsChinese && !en.IsChinese, "NativeText resolves Chinese and English catalogs.");
        Check(zh.CodexYesterdayMetricLabel == "昨日" && en.CodexYesterdayMetricLabel == "Yesterday",
            "Yesterday spend label is bilingual.");
        Check(zh.CodexLast7DaysMetricLabel == "7 日" && en.CodexLast7DaysMetricLabel == "7d",
            "7-day spend label is bilingual.");
        Check(zh.CodexSpendTrendTitle == "30 日趋势" && en.CodexSpendTrendTitle == "30-day trend",
            "30-day trend heading is bilingual.");
        Check(zh.CodexSpendModelsTitle == "模型构成 · 30 日" && en.CodexSpendModelsTitle == "Models · 30d",
            "Models spend heading is bilingual.");
        Check(zh.CodexUnknownModel == "未知模型" && en.CodexUnknownModel == "Unknown model",
            "Unknown model label is bilingual.");
        Check(zh.General == "常规" && en.General == "General"
            && zh.Notifications == "通知" && en.Notifications == "Notifications"
            && zh.Advanced == "高级" && en.Advanced == "Advanced"
            && zh.About == "关于" && en.About == "About",
            "Settings navigation copy is bilingual.");
        var now = new DateTimeOffset(2026, 12, 10, 12, 0, 0, TimeSpan.Zero);
        Check(!string.IsNullOrWhiteSpace(zh.SettingsSubtitle) && !string.IsNullOrWhiteSpace(en.SettingsSubtitle)
            && !string.IsNullOrWhiteSpace(zh.UnsavedChanges) && !string.IsNullOrWhiteSpace(en.DiscardChangesMessage)
            && !string.IsNullOrWhiteSpace(zh.VersionUnknown)
            && !string.IsNullOrWhiteSpace(zh.UpdateAvailableTitle(new Version(3, 1, 0)))
            && !string.IsNullOrWhiteSpace(en.UpdateAvailableBody)
            && !string.IsNullOrWhiteSpace(en.CodexAccountsHeading)
            && !string.IsNullOrWhiteSpace(en.ApiServiceNoQuota)
            && !string.IsNullOrWhiteSpace(en.Sub2ApiUnavailable)
            && !string.IsNullOrWhiteSpace(zh.ResetAt(now.AddHours(2), now))
            && !string.IsNullOrWhiteSpace(en.Freshness(now.AddMinutes(-2), now)),
            "Typed bilingual strings are populated.");

        var unknownSlot = new Sub2ApiAccountAvailabilityEntry(1, default, null);
        Check(zh.Sub2ApiAccountAvailabilityPercent(unknownSlot) == "未知"
            && en.Sub2ApiAccountAvailabilityPercent(unknownSlot) == "Unknown",
            "Unknown Sub2API slot renders bilingual Unknown text.");

        var dir = Path.Combine(Path.GetTempPath(), $"zgstokenbar-locale-contract-{Guid.NewGuid():N}");
        Directory.CreateDirectory(dir);
        try
        {
            var store = new AppSettingsStore(dir);
            File.WriteAllText(store.SettingsPath, """{"schemaVersion":2,"taskbarDocked":true}""");
            var migrated = store.Load();
            Check(migrated.Locale == "en", $"Missing locale preserves legacy en migration default (got '{migrated.Locale}').");
            migrated.Locale = "EN";
            migrated.Normalize();
            Check(migrated.Locale == "en", "EN normalizes to en.");
            migrated.Locale = "zh-TW";
            migrated.Normalize();
            Check(migrated.Locale == "zh-CN", "Non-English locale normalizes to zh-CN.");
        }
        finally
        {
            try { Directory.Delete(dir, recursive: true); } catch { }
        }
    }

    private static void TestPopoverGeometryAndWindowChrome()
    {
        Check(Math.Abs(TaskbarPopoverMath.EntranceEase(0) - 0) < 0.001
            && Math.Abs(TaskbarPopoverMath.EntranceEase(1) - 1) < 0.001
            && Math.Abs(TaskbarPopoverMath.ExitEase(0) - 0) < 0.001
            && Math.Abs(TaskbarPopoverMath.ExitEase(1) - 1) < 0.001,
            "Popover easing functions span [0, 1].");

        var body = TaskbarPopoverMath.BodyBounds(PopoverTailSide.Bottom, 240, 120, 8);
        var tail = TaskbarPopoverMath.TailPoints(PopoverTailSide.Bottom, body, 120, 8);
        Check(body.Width == 240 && body.Height == 120 && tail.Length == 3,
            "Popover body and triangular tail geometry match.");

        var offset = TaskbarPopoverMath.OffsetFromAnchor(new Point(100, 100), PopoverTailSide.Bottom, 3);
        Check(offset.Y > 100, "Bottom-tailed popover enters from slightly closer to anchor.");

        using var popover = new QuotaPopoverForm();
        Check(!popover.ShowInTaskbar && popover.TopMost,
            "QuotaPopoverForm stays topmost and hidden from the taskbar.");
        using var accounts = new CodexAccountsPopoverForm();
        Check(!accounts.ShowInTaskbar && accounts.TopMost,
            "CodexAccountsPopoverForm inherits no-taskbar topmost chrome.");
        using var hint = new TaskbarHintPopoverForm();
        Check(!hint.ShowInTaskbar && hint.TopMost,
            "TaskbarHintPopoverForm inherits no-taskbar topmost chrome.");
        using var usage = new SystemUsagePopoverForm();
        Check(!usage.ShowInTaskbar && usage.TopMost,
            "SystemUsagePopoverForm inherits no-taskbar topmost chrome.");
    }

    private static void TestTaskbarPlacementTrackAndFullscreenMath()
    {
        var screen = new Rectangle(0, 0, 1920, 1080);
        var taskbar = new Rectangle(0, 1032, 1920, 48);
        var tray = new Rectangle(1700, 1032, 220, 48);
        var track = new TaskbarPlacement.PlacementTrack("display1", screen, true, true, 6, 1700 - 200 - 6, 1034)
        {
            TaskbarBounds = taskbar,
            TrayBounds = tray,
        };
        var left = track.LocationAt(0);
        var right = track.LocationAt(1);
        Check(left.X == 6 && right.X == 1494 && left.Y == 1034,
            "Horizontal track clamps between left edge and tray clearance.");
        Check(Math.Abs(track.RelativePosition(track.Constrain(new Point(2000, 0))) - 1.0) < 0.001
            && Math.Abs(track.RelativePosition(track.Constrain(new Point(-50, 0))) - 0.0) < 0.001,
            "Track ratio clamps cleanly to [0, 1].");

        var maximized = new Rectangle(0, 0, 1920, 1032);
        var fullscreen = new Rectangle(0, 0, 1920, 1080);
        Check(!TaskbarPlacement.CoversMonitor(maximized, screen)
            && TaskbarPlacement.CoversMonitor(fullscreen, screen),
            "Fullscreen check distinguishes maximized work-area windows from true fullscreen windows.");
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }
}
