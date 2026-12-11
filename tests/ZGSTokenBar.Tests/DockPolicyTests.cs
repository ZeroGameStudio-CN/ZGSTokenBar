using System.Drawing;
using System.Reflection;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

internal static class DockPolicyTests
{
    internal static void Run(string? captures = null)
    {
        ProcessObservations();
        RingWindowPolicyAndDualRing();
        foreach (var dpi in new[] { 96, 192 })
        {
            foreach (var definition in ProviderCatalog.All) AccountStates(definition, dpi, captures);
            StableSelection(dpi);
            NativeAccounts(dpi);
            ExpandedLoading(dpi);
        }
    }

    private static void RingWindowPolicyAndDualRing()
    {
        var now = DateTimeOffset.UtcNow;
        var windows = new QuotaWindow[]
        {
            new("5h", 18, now.AddHours(3), TimeSpan.FromHours(5)),
            new("7d", 82, now.AddDays(2), TimeSpan.FromDays(7)),
        };

        var autoSel = DockRingWindowPolicy.Select(windows, DockRingWindowPolicy.Auto);
        Check(autoSel.Primary?.Label == "7d" && autoSel.Secondary?.Label == "5h" && !autoSel.WeeklyBlocked,
            "Auto ring window selects tightest (7d) as primary and 5h as secondary.");

        var fiveSel = DockRingWindowPolicy.Select(windows, DockRingWindowPolicy.FiveHour);
        Check(fiveSel.Primary?.Label == "5h" && fiveSel.Secondary?.Label == "7d" && !fiveSel.WeeklyBlocked,
            "5h ring mode selects 5h as primary and 7d as secondary.");

        var sevenSel = DockRingWindowPolicy.Select(windows, DockRingWindowPolicy.SevenDay);
        Check(sevenSel.Primary?.Label == "7d" && sevenSel.Secondary?.Label == "5h",
            "7d ring mode selects 7d as primary and 5h as secondary.");

        var weeklyBlockedSel = DockRingWindowPolicy.Select(
            [new("5h", 15, now.AddHours(3), TimeSpan.FromHours(5)), new("7d", 100, now.AddDays(1), TimeSpan.FromDays(7))],
            DockRingWindowPolicy.FiveHour);
        Check(weeklyBlockedSel.Primary?.Label == "5h" && weeklyBlockedSel.Secondary?.Label == "7d" && weeklyBlockedSel.WeeklyBlocked,
            "Viewing 5h while 7d is exhausted preserves WeeklyBlocked warning.");

        // Antigravity group-scoped selection stays inside the highlighted group.
        var agyWindows = new UsageWindow[]
        {
            new("argon-7d", "Argon · 7d", 54, now.AddDays(3), TimeSpan.FromDays(7)) { Highlighted = true },
            new("argon-5h", "Argon · 5h", 9, now.AddHours(3), TimeSpan.FromHours(5)) { Highlighted = true },
            new("other-5h", "Other · 5h", 95, now.AddHours(2), TimeSpan.FromHours(5)) { Highlighted = false },
        };
        var agy5h = DockRingWindowPolicy.SelectUsage(agyWindows, DockRingWindowPolicy.FiveHour, scopeToHighlightedGroup: true);
        Check(agy5h.Primary?.Id == "argon-5h" && agy5h.Secondary?.Id == "argon-7d",
            "Antigravity 5h mode stays inside the highlighted primary group.");

        // Antigravity Auto mode picks the tightest window inside the highlighted group rather than candidates[0].
        var agyAutoWindows = new UsageWindow[]
        {
            new("argon-5h", "Argon · 5h", 10, now.AddHours(3), TimeSpan.FromHours(5)) { Highlighted = true },
            new("argon-7d", "Argon · 7d", 95, now.AddDays(3), TimeSpan.FromDays(7)) { Highlighted = true },
            new("other-5h", "Other · 5h", 99, now.AddHours(2), TimeSpan.FromHours(5)) { Highlighted = false },
        };
        var agyAuto = DockRingWindowPolicy.SelectUsage(agyAutoWindows, DockRingWindowPolicy.Auto, scopeToHighlightedGroup: true);
        Check(agyAuto.Primary?.Id == "argon-7d" && agyAuto.Secondary?.Id == "argon-5h",
            "Antigravity Auto mode selects the tightest window (95% used) within the highlighted group.");

        // AppSettings normalization & round-trip persistence.
        var tempDir = Path.Combine(Path.GetTempPath(), $"zgstokenbar-ring-settings-{Guid.NewGuid():N}");
        Directory.CreateDirectory(tempDir);
        try
        {
            var store = new AppSettingsStore(tempDir);
            var settings = new AppSettings
            {
                DockRingWindowMode = "7D",
                DockRingProviderWindowModes = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase)
                {
                    ["Antigravity"] = "5h",
                    ["  "] = "5h",
                },
            };
            store.Save(settings);
            var loaded = store.Load();
            Check(loaded.DockRingWindowMode == DockRingWindowPolicy.SevenDay
                && loaded.DockRingProviderWindowModes.Count == 1
                && loaded.DockRingProviderWindowModes["antigravity"] == DockRingWindowPolicy.FiveHour,
                "DockRingWindowMode and per-provider overrides normalize and survive JSON persistence.");
        }
        finally
        {
            try { Directory.Delete(tempDir, true); } catch { }
        }

        // BarForm builds concentric dual-ring data and syncs CodexConversationDisplay + QuotaPopoverForm click switching.
        var codexCard = new QuotaCard("codex:active", ProviderKind.Codex, "Codex · 1", "pro", "#10a37f", true, windows)
        {
            HasAccountIdentity = true,
        };
        using var bar = new BarForm(
            new AppSettings { EnableAnimations = false, DockRingWindowMode = DockRingWindowPolicy.SevenDay },
            new QuotaSnapshot([codexCard], [], now),
            renderOnly: true,
            renderDpi: 144,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
        bar.SetUsageProviderActivity(UsageProviderIds.Codex, true);
        Paint(bar);
        var ring7d = Plan(bar).Visible.Single();
        Check(ring7d.RemainingPercent is { } r7 && Math.Abs(r7 - 18) < 0.01
            && ring7d.SecondaryRemainingPercent is { } s5 && Math.Abs(s5 - 82) < 0.01
            && ring7d.PrimaryWindowLabel == "7d" && ring7d.SecondaryWindowLabel == "5h",
            "7d dock ring exposes 7d outer remaining (18%) and 5h inner remaining (82%).");

        bar.ApplyDockRingWindowSelection(UsageProviderIds.Codex, DockRingWindowPolicy.FiveHour, notify: false);
        Paint(bar);
        var ring5h = Plan(bar).Visible.Single();
        Check(ring5h.RemainingPercent is { } r5 && Math.Abs(r5 - 82) < 0.01
            && ring5h.SecondaryRemainingPercent is { } s7 && Math.Abs(s7 - 18) < 0.01,
            "Per-provider 5h override swaps outer/inner arcs cleanly.");

        // Dual-ring painter renders cleanly at 96 and 192 DPI with distinct pixels vs single-ring.
        foreach (var dpi in new[] { 96, 192 })
        {
            using var dualBmp = RenderSingleRing(ring5h, dpi);
            using var singleBmp = RenderSingleRing(ring5h with { SecondaryRemainingPercent = null }, dpi);
            var diffPixels = 0;
            for (var y = 0; y < dualBmp.Height; y++)
                for (var x = 0; x < dualBmp.Width; x++)
                    if (dualBmp.GetPixel(x, y) != singleBmp.GetPixel(x, y)) diffPixels++;
            Check(diffPixels > 15, $"Concentric dual-ring draws a visible inner arc at {dpi} DPI.");
        }

        // QuotaPopoverForm emits RingWindowSelected when clicking top window chip or detail row.
        using var quotaPopover = new QuotaPopoverForm();
        using var logo = new Bitmap(16, 16);
        using var clock = new Bitmap(16, 16);
        (string ProviderId, string? Mode)? picked = null;
        quotaPopover.RingWindowSelected += (_, e) => picked = e;
        var popContent = new QuotaPopoverContent(
            codexCard,
            windows[0],
            null,
            now,
            null,
            true,
            RingProviderId: UsageProviderIds.Codex,
            EffectiveRingWindowMode: DockRingWindowPolicy.FiveHour,
            HasProviderRingOverride: true);
        using (var _ = quotaPopover.RenderForTest(popContent, NativeText.For("zh-CN"), logo, clock, 96, now)) { }
        var chip = quotaPopover.WindowChipBoundsForAcceptance;
        Check(chip.Width > 0 && quotaPopover.WindowRowTargetsForAcceptance.Count == 2,
            "QuotaPopoverForm exposes clickable window chip and 5h/7d detail rows.");
        Check(quotaPopover.ActivateAtLogicalPoint(new PointF(chip.X + 4f, chip.Y + 4f))
            && picked == (UsageProviderIds.Codex, DockRingWindowPolicy.SevenDay),
            "Clicking window chip advances provider override from 5h to 7d.");
        var row5h = quotaPopover.WindowRowTargetsForAcceptance.First(r => r.WindowKind == DockRingWindowPolicy.FiveHour);
        Check(quotaPopover.ActivateAtLogicalPoint(new PointF(row5h.Bounds.X + 10f, row5h.Bounds.Y + 5f))
            && picked == (UsageProviderIds.Codex, null),
            "Clicking the already-pinned 5h row clears the provider override back to global.");

        // Default ring window mode is 7d (weekly), while explicit Auto/5h remain selectable.
        Check(new AppSettings().DockRingWindowMode == DockRingWindowPolicy.SevenDay
            && DockRingWindowPolicy.NormalizeMode(null) == DockRingWindowPolicy.SevenDay
            && DockRingWindowPolicy.NormalizeMode("auto") == DockRingWindowPolicy.Auto,
            "Default taskbar ring window mode is 7d while explicit auto remains supported.");

        // Clicking window chip while in Auto immediately flips to the complementary window (5h <-> 7d).
        Check(DockRingWindowPolicy.NextModeForDisplayed(DockRingWindowPolicy.Auto, DockRingWindowPolicy.FiveHour) == DockRingWindowPolicy.SevenDay
            && DockRingWindowPolicy.NextModeForDisplayed(DockRingWindowPolicy.Auto, DockRingWindowPolicy.SevenDay) == DockRingWindowPolicy.FiveHour,
            "NextModeForDisplayed flips immediately to the opposite window when starting from Auto.");

        // Popover switchable check agrees with ring policy: null-usage windows are not switchable, while
        // duration-less ID-classified usage windows remain switchable via projected WindowKind.
        var null7dCard = codexCard with
        {
            Windows = [new("5h", 20, now.AddHours(3), TimeSpan.FromHours(5)), new("7d", null, now.AddDays(2), TimeSpan.FromDays(7))],
        };
        using (var _ = quotaPopover.RenderForTest(
            popContent with { Card = null7dCard, Window = null7dCard.Windows[0] },
            NativeText.For("zh-CN"), logo, clock, 96, now)) { }
        Check(quotaPopover.WindowChipBoundsForAcceptance.IsEmpty && quotaPopover.WindowRowTargetsForAcceptance.Count == 0,
            "A null-usage 7d window cannot enable dead ring-window switching controls in the popover.");

        var idClassifiedProvider = new UsageProviderSnapshot("grok", "Grok", "#4cc9e0", 1, []);
        var idClassifiedAccount = new UsageAccountSnapshot("acc", "grok@example.test", "Pro", "auth",
            [
                new("5h", "Session", 25, now.AddHours(3), null),
                new("7d", "Weekly quota", 65, now.AddDays(4), null),
            ],
            null, null, [], UsageFreshness.Current, now, null);
        var projectedIdCard = BarForm.UsageQuotaCardWithSelection(idClassifiedProvider, idClassifiedAccount, "Grok", DockRingWindowPolicy.SevenDay)!.Value;
        using (var _ = quotaPopover.RenderForTest(
            popContent with { Card = projectedIdCard.Card, Window = projectedIdCard.Window, RingProviderId = "grok" },
            NativeText.For("zh-CN"), logo, clock, 96, now)) { }
        Check(quotaPopover.WindowChipBoundsForAcceptance.Width > 0 && quotaPopover.WindowRowTargetsForAcceptance.Count == 2,
            "Duration-less usage windows classified by ID retain WindowKind so popover switching matches the dual-ring dock.");

        // Saving Settings preserves live non-dialog UsageProviderOrder, DockRingProviderWindowModes, and unedited DockRingWindowMode.
        var dialogResult = new AppSettings
        {
            DockRingWindowMode = DockRingWindowPolicy.SevenDay,
            UsageProviderOrder = ["codex", "agy"],
            DockRingProviderWindowModes = new Dictionary<string, string> { ["codex"] = "7d" },
        };
        var liveNow = new AppSettings
        {
            DockRingWindowMode = DockRingWindowPolicy.FiveHour,
            UsageProviderOrder = ["grok", "codex", "agy"],
            DockRingProviderWindowModes = new Dictionary<string, string> { ["claude"] = "5h" },
        };
        QuotaApplicationContext.MergeLiveNonDialogSettings(dialogResult, liveNow, preserveDockRingWindowMode: true);
        Check(dialogResult.DockRingWindowMode == DockRingWindowPolicy.FiveHour
            && dialogResult.UsageProviderOrder.SequenceEqual(["grok", "codex", "agy"], StringComparer.Ordinal)
            && dialogResult.DockRingProviderWindowModes.Count == 1
            && dialogResult.DockRingProviderWindowModes["claude"] == DockRingWindowPolicy.FiveHour,
            "Saving unrelated Settings edits preserves live dock ring mode, per-provider overrides, and tab order.");
        var editedDialogResult = new AppSettings { DockRingWindowMode = DockRingWindowPolicy.Auto };
        QuotaApplicationContext.MergeLiveNonDialogSettings(editedDialogResult, liveNow, preserveDockRingWindowMode: false);
        Check(editedDialogResult.DockRingWindowMode == DockRingWindowPolicy.Auto,
            "Explicitly editing DockRingWindowMode inside Settings still applies the chosen value.");
    }

    private static Bitmap RenderSingleRing(GlassDockRing ring, int dpi)
    {
        var scale = dpi / 96f;
        var plan = GlassDockLayout.Plan([ring], 4, showRouter: false);
        var bmp = new Bitmap((int)Math.Ceiling(plan.Width * scale), (int)Math.Ceiling((GlassDockLayout.Height + 6) * scale));
        using var g = Graphics.FromImage(bmp);
        g.ScaleTransform(scale, scale);
        using var font = new Font("Segoe UI", 9f, FontStyle.Bold, GraphicsUnit.Pixel);
        GlassDockPainter.Draw(g, new GlassDockScene(false, plan.Width, 1f / scale, plan, [new(ring, null, "Codex", false)],
            false, false, null, false, null, null, null, null, false, null, false, false), font);
        return bmp;
    }

    private static void ProcessObservations()
    {
        CockpitCodexInstanceActivity.ProcessEntry[] processes = [new(1, 0, "launcher"), new(100, 1, "ZGSTokenBar"),
            new(101, 100, "cmd"), new(102, 101, "grok"), new(103, 102, "agy"), new(200, 1, "CoDeX"),
            new(201, 1, "Claude-Code"), new(202, 1, "Antigravity"), new(203, 1, "Cursor"),
            new(204, 1, "Code"), new(205, 1, "opencode"), new(206, 1, "gh")];
        var state = ProviderProcessActivity.FromProcessSnapshot(processes, 100);
        Check(state[UsageProviderIds.Grok] is false, "The observer's CLI remains idle even through a cmd/worker descendant chain.");
        foreach (var id in new[] { UsageProviderIds.Codex, UsageProviderIds.Claude, UsageProviderIds.Antigravity,
            UsageProviderIds.Cursor, UsageProviderIds.Copilot, UsageProviderIds.OpenCode })
            Check(state[id] is true, "Registered client aliases share the same process observation.");
        foreach (var id in new[] { UsageProviderIds.DeepSeek, UsageProviderIds.Xai, UsageProviderIds.OpenRouter })
            Check(state[id] is null, "API-only providers have unknown activity instead of fabricated usage-based activity.");
        var cliOnly = ProviderProcessActivity.FromProcessSnapshot([new(206, 1, "gh")], 100);
        Check(cliOnly[UsageProviderIds.Copilot] is false, "An ordinary GitHub CLI command does not count as Copilot activity.");
        var bot = ProviderProcessActivity.FromProcessSnapshot([new(300, 1, "Grok Bot")], 100);
        Check(bot[UsageProviderIds.Grok] is true, "The running Grok Bot desktop client promotes its signed-in Grok account.");
        var trayOnlyBot = ProviderProcessActivity.FromProcessSnapshot(
            [new(300, 1, "Grok Bot"), new(301, 300, "Grok Bot")], 100, new HashSet<int>());
        Check(trayOnlyBot[UsageProviderIds.Grok] is false, "A tray-hidden Grok Bot without any visible top-level window is treated as idle.");
        var visibleBot = ProviderProcessActivity.FromProcessSnapshot(
            [new(300, 1, "Grok Bot"), new(301, 300, "Grok Bot")], 100, new HashSet<int> { 300 });
        Check(visibleBot[UsageProviderIds.Grok] is true, "A Grok Bot process with a visible top-level window counts as active.");
        var cliGrok = ProviderProcessActivity.FromProcessSnapshot(
            [new(302, 1, "grok")], 100, new HashSet<int>());
        Check(cliGrok[UsageProviderIds.Grok] is true, "Headless Grok CLI counts as active without a desktop window.");
        var trayOnlyAgy = ProviderProcessActivity.FromProcessSnapshot(
            [new(305, 1, "Antigravity")], 100, new HashSet<int>());
        Check(trayOnlyAgy[UsageProviderIds.Antigravity] is false, "A background Antigravity process with no visible window is treated as idle.");
        var unrelatedChildWindow = ProviderProcessActivity.FromProcessSnapshot(
            [new(305, 1, "Antigravity"), new(309, 305, "chrome")], 100, new HashSet<int> { 309 });
        Check(unrelatedChildWindow[UsageProviderIds.Antigravity] is false,
            "A tray-hidden desktop app must not stay active solely because an unrelated child process owns a visible window.");
        var cliAgy = ProviderProcessActivity.FromProcessSnapshot(
            [new(306, 1, "agy")], 100, new HashSet<int>());
        Check(cliAgy[UsageProviderIds.Antigravity] is true, "Headless agy CLI counts as active without a desktop window.");
        var ownBot = ProviderProcessActivity.FromProcessSnapshot([new(100, 1, "ZGSTokenBar"), new(301, 100, "Grok Bot")], 100);
        Check(ownBot[UsageProviderIds.Grok] is false, "A matching helper owned by the observer still cannot fabricate activity.");
        Check(ProviderProcessActivity.FromProcessSnapshot(null, 100).Values.All(value => value is null),
            "A failed process snapshot is unknown for every provider.");

        // Per-account live Antigravity instance matching (default + Cockpit --user-data-dir + hidden process filtering)
        var agyRoot = Directory.CreateTempSubdirectory("zgstokenbar-agy-active-");
        try
        {
            var defaultDir = Path.Combine(agyRoot.FullName, "default");
            var cockpitActiveDir = Path.Combine(agyRoot.FullName, "cockpit ultra2");
            var cockpitHiddenDir = Path.Combine(agyRoot.FullName, "cockpit hidden");
            Directory.CreateDirectory(defaultDir);
            Directory.CreateDirectory(cockpitActiveDir);
            Directory.CreateDirectory(cockpitHiddenDir);
            File.WriteAllText(Path.Combine(defaultDir, "app_storage.json"), """{"agy.onboarding.lastLoginUsername":"\"alpha@example.test\""}""");
            File.WriteAllText(Path.Combine(cockpitActiveDir, "app_storage.json"), """{"agy.onboarding.lastLoginUsername":"beta@example.test"}""");
            File.WriteAllText(Path.Combine(cockpitHiddenDir, "app_storage.json"), """{"agy.onboarding.lastLoginUsername":"gamma@example.test"}""");

            CockpitCodexInstanceActivity.ProcessEntry[] agyProcs =
            [
                new(100, 1, "ZGSTokenBar"),
                new(400, 1, "Antigravity"),
                new(401, 400, "Antigravity"),
                new(500, 1, "Antigravity"),
                new(600, 1, "Antigravity"),
            ];
            var cmdLines = new Dictionary<int, string>
            {
                [400] = "\"Antigravity.exe\"",
                [401] = "\"Antigravity.exe\" --type=renderer",
                [500] = $"\"Antigravity.exe\" --user-data-dir=\"{cockpitActiveDir}\"",
                [600] = $"\"Antigravity.exe\" --user-data-dir=\"{cockpitHiddenDir}\"",
            };
            var activeAgy = AntigravityInstanceActivity.FromProcessSnapshot(
                agyProcs,
                observerId: 100,
                visibleWindowProcessIds: new HashSet<int> { 400, 500 },
                readCommandLine: pid => cmdLines.GetValueOrDefault(pid),
                defaultUserDataDirectory: defaultDir,
                readCliAccount: () => "cli@example.test");
            var alphaHash = AppSettingsStore.HashUsageIdentity("alpha@example.test")!;
            var betaHash = AppSettingsStore.HashUsageIdentity("beta@example.test")!;
            var gammaHash = AppSettingsStore.HashUsageIdentity("gamma@example.test")!;
            Check(activeAgy is not null && activeAgy.Count == 2
                && activeAgy.Contains(alphaHash) && activeAgy.Contains(betaHash) && !activeAgy.Contains(gammaHash),
                "Active Antigravity instance matching resolves visible default and Cockpit --user-data-dir accounts while excluding hidden instances.");

            var unreadableOnly = AntigravityInstanceActivity.FromProcessSnapshot(
                [new(100, 1, "ZGSTokenBar"), new(700, 1, "Antigravity")],
                observerId: 100,
                visibleWindowProcessIds: new HashSet<int> { 700 },
                readCommandLine: _ => null,
                defaultUserDataDirectory: defaultDir);
            Check(unreadableOnly is { Count: 0 },
                "A visible Antigravity process with an unreadable command line is not misattributed to the default profile directory.");
            var agyDef = ProviderCatalog.Find(UsageProviderIds.Antigravity)!;
            var now = DateTimeOffset.UtcNow;
            using var bar = Bar(96);
            var agyAccounts = new[]
            {
                new UsageAccountSnapshot("antigravity", "alpha@example.test", "g1-ultra-tier", "agy-cli",
                    [Window(20)], null, null, [], UsageFreshness.Current, now, null) { IdentityHash = alphaHash },
                new UsageAccountSnapshot("cockpit:b", "b***a@example.test", "g1-ultra-tier", CockpitAccountSync.SourceKind,
                    [Window(35)], null, null, [], UsageFreshness.Cached, now, null) { IdentityHash = betaHash },
                new UsageAccountSnapshot("cockpit:g", "g***a@example.test", "g1-ultra-tier", CockpitAccountSync.SourceKind,
                    [Window(10)], null, null, [], UsageFreshness.Cached, now, null) { IdentityHash = gammaHash },
            };
            bar.SetUsageProviderActivities(new Dictionary<string, bool?> { [agyDef.Id] = true }, activeAgy);
            Publish(bar, agyDef, agyAccounts);
            var agyPlan = Plan(bar);
            Check(agyPlan.Visible.Count == 2 && agyPlan.OverflowCount == 1
                && agyPlan.Visible.All(ring => ring.InUse),
                "Running Cockpit Antigravity account appears before collapse alongside the local account while idle account folds into +N.");
        }
        finally { agyRoot.Delete(recursive: true); }

        // Legacy persisted glassDockMaxRings=4 upgrades to the 8-ring active cap while preserving explicit custom caps.
        var settingsDir = Directory.CreateTempSubdirectory("zgstokenbar-maxrings-mig-");
        try
        {
            var store = new AppSettingsStore(settingsDir.FullName);
            File.WriteAllText(store.SettingsPath, """{"schemaVersion":2,"glassDockMaxRings":4,"pluginEnablementDecisions":[],"autoEnabledPlugins":[]}""");
            Check(store.Load().GlassDockMaxRings == GlassDockLayout.MaxVisibleRings,
                "Legacy persisted glassDockMaxRings=4 upgrades to MaxVisibleRings (8) so active accounts stay visible before collapse.");
            File.WriteAllText(store.SettingsPath, """{"schemaVersion":2,"glassDockMaxRings":3,"pluginEnablementDecisions":[],"autoEnabledPlugins":[]}""");
            Check(store.Load().GlassDockMaxRings == 3, "Explicit non-legacy glassDockMaxRings values are preserved.");
        }
        finally { settingsDir.Delete(recursive: true); }
    }

    private static void AccountStates(ProviderDefinition definition, int dpi, string? captures)
    {
        using var bar = Bar(dpi);
        var account = Account("a", 30);
        Publish(bar, definition, [account]);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 1, "First-seen unknown activity is reachable in overflow.");
        bar.SetUsageProviderActivity(definition.Id, true);
        Paint(bar);
        var identity = Plan(bar).Visible.Single().StableId;
        foreach (double? used in new double?[] { 0, 100, null, 67 })
        {
            Publish(bar, definition, [account with { Windows = [Window(used)], Freshness = UsageFreshness.Unavailable }]);
            if (definition.Id == UsageProviderIds.Antigravity && used is null)
            {
                Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 0,
                    "AGY with no returned quota stays out of the dock until a real percentage is available.");
                continue;
            }
            Check(Plan(bar).Visible is [{ } ring] && ring.StableId == identity && ring.InUse,
                "Zero, exhausted, unknown and changing quota readings cannot hide or replace an active account.");
        }
        bar.SetUsageProviderActivity(definition.Id, null); Paint(bar);
        Check(Plan(bar).Visible.Count == 1, "A temporary observation failure preserves the last active state.");
        if (captures is not null)
        {
            Directory.CreateDirectory(captures);
            using var image = new Bitmap(bar.Width, bar.Height); bar.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size));
            image.Save(Path.Combine(captures, $"unified-{definition.Id}-{dpi}.png"));
        }
        bar.SetUsageProviderActivity(definition.Id, false); Paint(bar);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 1, "Idle accounts fold even with an exhausted quota or error.");
        bar.SetUsageProviderActivity(definition.Id, null); Paint(bar);
        Check(Plan(bar).Visible.Count == 0, "An observation failure cannot promote a previously idle account.");
        Publish(bar, definition, [account with { Freshness = UsageFreshness.MissingCredentials }]);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 0, "Signed-out modules do not invent overflow accounts.");
        Publish(bar, definition, [account with { SourceKind = "probe", Freshness = UsageFreshness.Loading }]);
        Check(Plan(bar).OverflowCount == 0, "An installed-only loading probe is not a signed-in account.");
        Publish(bar, definition, [account]);
        bar.SetUsageProviderActivity(definition.Id, true); bar.SetHiddenDockItems([definition.Id]); Paint(bar);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 0, "Manual provider hiding overrides activity.");
    }

    private static void StableSelection(int dpi)
    {
        var definition = ProviderCatalog.Find(UsageProviderIds.Grok)!;
        using var bar = Bar(dpi);
        var sixActive = Enumerable.Range(0, 6).Select(index => Account(index.ToString(), index * 15)).ToArray();
        bar.SetUsageProviderActivity(definition.Id, true); Publish(bar, definition, sixActive);
        Check(Plan(bar).Visible.Count == 6 && Plan(bar).OverflowCount == 0,
            "Six active accounts all stay visible before collapse under the 8-ring active cap.");

        var accounts = Enumerable.Range(0, 10).Select(index => Account(index.ToString(), index * 10)).ToArray();
        Publish(bar, definition, accounts);
        var before = Plan(bar).Visible.Select(ring => ring.StableId).ToArray();
        Check(before.Length == GlassDockLayout.MaxVisibleRings && Plan(bar).OverflowCount == 2,
            "More than eight active accounts keep a bounded primary row.");
        foreach (double? used in new double?[] { 100, 0, null, 51 })
        {
            Publish(bar, definition, accounts.Reverse().Select(account => account with { Windows = [Window(used)] }).ToArray());
            Check(Plan(bar).Visible.Select(ring => ring.StableId).SequenceEqual(before),
                "Quota changes and response ordering cannot rotate the selected primary accounts.");
        }
        var width = bar.Width;
        bar.SetGlassExpandedForAcceptance(true); Paint(bar);
        Check(Plan(bar).Visible.Count == 10 && Plan(bar).Visible.Take(GlassDockLayout.MaxVisibleRings).Select(ring => ring.StableId).SequenceEqual(before),
            "Expansion preserves the primary positions before revealing the remaining accounts.");
        var hiddenAccount = bar.DockVisibilityEntries().First().Id;
        bar.SetHiddenDockItems([hiddenAccount]); Paint(bar);
        Check(Plan(bar).Visible.Count == 9, "A manually hidden account stays hidden during expansion.");
        bar.SetHiddenDockItems([definition.Id]); Paint(bar);
        Check(Plan(bar).Visible.Count == 0 && bar.DockVisibilityEntries().All(item => !item.Visible),
            "A legacy provider-level hide covers every account without rewriting settings.");
        bar.SetHiddenDockItems([]); bar.SetGlassExpandedForAcceptance(false); Paint(bar);
        Check(bar.Width == width, "Collapsing restores the same bounded geometry.");
    }

    private static void NativeAccounts(int dpi)
    {
        var now = DateTimeOffset.UtcNow;
        QuotaCard Card(string id, bool active, double? used) => new(id, ProviderKind.Codex, "Codex · " + id, "pro", "#10a37f",
            active, [new("7d", used, now.AddDays(3), TimeSpan.FromDays(7))]) { HasAccountIdentity = true };
        using var bar = new BarForm(new AppSettings { EnableAnimations = false },
            new QuotaSnapshot([Card("a", true, null), Card("b", false, 100)], [], now), renderOnly: true, renderDpi: dpi,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
        bar.SetUsageProviderActivity(UsageProviderIds.Codex, true); Paint(bar);
        Check(bar.VisibleCodexAccountCount == 1 && Plan(bar).OverflowCount == 1,
            "A provider's active client cannot promote an account that is not bound to it.");
        bar.SetUsageProviderActivity(UsageProviderIds.Codex, false); Paint(bar);
        Check(bar.VisibleCodexAccountCount == 0 && Plan(bar).OverflowCount == 2,
            "Signed-in native accounts remain reachable after the client stops, including unknown and exhausted quota.");
        bar.SetSnapshot(new QuotaSnapshot([new("signed-out", ProviderKind.Codex, "Codex", null, "#10a37f", true,
            [new("7d", null, null, TimeSpan.FromDays(7))])], [], now));
        bar.SetUsageProviderActivity(UsageProviderIds.Codex, true); Paint(bar);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 0,
            "A running client cannot turn an unsigned native placeholder into an account.");
    }

    private static void ExpandedLoading(int dpi)
    {
        using var bar = new BarForm(new AppSettings { EnableAnimations = false, GlassDockExpanded = true },
            QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: dpi);
        Paint(bar);
        var definition = ProviderCatalog.Find(UsageProviderIds.Grok)!;
        bar.SetUsageProviderActivity(definition.Id, false); Publish(bar, definition, [Account("a", null)]);
        Check(Plan(bar).Visible.Count == 1, "An explicit expansion survives an initially empty/loading account set.");
        Publish(bar, definition, []); Publish(bar, definition, [Account("a", 0)]);
        Check(Plan(bar).Visible.Count == 1, "Delayed readings do not silently collapse the user's expanded choice.");
        bar.SetGlassExpandedForAcceptance(false); Paint(bar);
        Check(Plan(bar).Visible.Count == 0 && Plan(bar).OverflowCount == 1, "Explicit collapse still folds the idle account.");
    }

    private static BarForm Bar(int dpi) => new(new AppSettings { EnableAnimations = false },
        QuotaSnapshot.Empty(DateTimeOffset.UtcNow), renderOnly: true, renderDpi: dpi, activeProviders: new HashSet<ProviderKind>());
    private static UsageWindow Window(double? used) => new("quota", "Quota", used, DateTimeOffset.UtcNow.AddDays(1), TimeSpan.FromDays(7));
    private static UsageAccountSnapshot Account(string id, double? used) => new(id, "a***@example.test", "fixture", "fixture-login",
        [Window(used)], null, null, [], UsageFreshness.Current, DateTimeOffset.UtcNow, null);
    private static void Publish(BarForm bar, ProviderDefinition definition, UsageAccountSnapshot[] accounts)
    {
        var provider = new UsageProviderSnapshot(definition.Id, definition.DisplayName, definition.Accent, definition.Order, accounts);
        bar.SetUsageBoard(new([provider]));
        bar.SetPluginMiniCards([new(definition.Id, definition.DisplayName, UsageProjection.MiniCard(provider, true), new Dictionary<string, string>())]);
        Paint(bar);
    }
    private static GlassDockPlan Plan(BarForm bar) => (GlassDockPlan)typeof(BarForm).GetMethod("CurrentGlassPlan",
        BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(bar, null)!;
    private static void Paint(BarForm bar) { using var image = new Bitmap(bar.Width, bar.Height); bar.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size)); }
    private static void Check(bool condition, string message) { if (!condition) throw new InvalidOperationException(message); }
}
