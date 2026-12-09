using System.Drawing;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Plugin.AiGatewayObserver;

internal partial class Program
{
    static void TestNativeSettingsPanelContract()
    {
        using (var settings = new SettingsForm(new AppSettings { Locale = "zh-CN" }, 192))
        {
            var area = System.Windows.Forms.Screen.PrimaryScreen!.WorkingArea;
            settings.Location = new Point(area.Left + (area.Width - settings.Width) / 2, area.Top + (area.Height - settings.Height) / 2);
            settings.Show();
            System.Windows.Forms.Application.DoEvents();
            var title = DescendantControls(settings).OfType<System.Windows.Forms.Label>()
                .First(label => Equals(label.Tag, "settings.page.title"));
            Equal(true, Math.Abs(title.Font.Size - 14f * 96 / 72 * 2) < .1f,
                $"production settings heading scales once (actual {title.Font.Size}, native DPI {settings.DeviceDpi})");
            settings.Hide();
        }
        using (var hiddenSettings = new System.Windows.Forms.Form
               {
                   ShowInTaskbar = false,
                   StartPosition = System.Windows.Forms.FormStartPosition.Manual,
                   Location = new Point(-20_000, -20_000),
               })
        {
            hiddenSettings.Show();
            System.Windows.Forms.Application.DoEvents();
            hiddenSettings.Hide();
            System.Windows.Forms.Application.DoEvents();
            Equal(false, hiddenSettings.Visible, "settings fixture starts hidden");

            QuotaApplicationContext.RestoreSettingsWindow(hiddenSettings);
            System.Windows.Forms.Application.DoEvents();
            Equal(true, hiddenSettings.Visible, "opening settings restores an existing hidden window");
            hiddenSettings.Hide();
        }

        var visibleSettingsBounds = new Rectangle(-1200, 100, 720, 540);
        Equal(
            visibleSettingsBounds.Location,
            QuotaApplicationContext.RestoredSettingsLocation(
                visibleSettingsBounds,
                [new Rectangle(-1920, 0, 1920, 1080), new Rectangle(0, 0, 1920, 1080)],
                new Rectangle(0, 0, 1920, 1080)),
            "settings already intersecting a monitor keep their location");
        Equal(
            new Point(240, 330),
            QuotaApplicationContext.RestoredSettingsLocation(
                new Rectangle(-20_000, -20_000, 720, 540),
                [new Rectangle(0, 0, 1920, 1080)],
                new Rectangle(100, 200, 1000, 800)),
            "off-screen settings center inside the Bar working area");

        Equal("3.0.0", SettingsForm.ReadSemanticVersion(), "settings reads the Native assembly semantic version");
        Equal(
            new Size(992, 688),
            SettingsForm.ConstrainOuterSize(new Size(1240, 1280), new Rectangle(0, 0, 1024, 720), 16),
            "settings clamps both axes to the synthetic work area with a physical safe margin");
        Equal(
            new Size(620, 640),
            SettingsForm.ConstrainOuterSize(new Size(620, 640), new Rectangle(0, 0, 1920, 1080), 16),
            "settings clamp never enlarges the requested window");

        var rejectedSyntheticArea = false;
        try
        {
            using var invalid = new SettingsForm(
                new AppSettings(),
                96,
                renderOnly: false,
                renderWorkingArea: new Rectangle(0, 0, 1024, 720));
        }
        catch (ArgumentException)
        {
            rejectedSyntheticArea = true;
        }
        Equal(true, rejectedSyntheticArea, "production settings reject synthetic monitor geometry");

        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                foreach (var constrained in new[] { false, true })
                {
                    using var form = new SettingsForm(
                        new AppSettings
                        {
                            Locale = locale,
                        },
                        dpi,
                        renderOnly: true,
                        renderWorkingArea: constrained ? new Rectangle(0, 0, 1024, 720) : null);
                    var descendants = DescendantControls(form).ToArray();
                    var designedFonts = descendants.Select(control => (Control: control, Font: control.Font)).ToArray();
                    LayoutControlTree(form);
                    for (var open = 0; open < 2; open++)
                    {
                        var rewrittenFonts = new List<Font>();
                        if (open > 0)
                        {
                            // Model Windows rewriting already scaled fonts between native opens.
                            foreach (var (control, font) in designedFonts)
                            {
                                var inflated = new Font(font.FontFamily, font.Size * 2, font.Style, font.Unit);
                                rewrittenFonts.Add(inflated);
                                control.Font = inflated;
                            }
                        }
                        form.Show();
                        System.Windows.Forms.Application.DoEvents();
                        LayoutControlTree(form);
                        foreach (var (control, font) in designedFonts)
                        {
                            Equal(true, Math.Abs(control.Font.Size - font.Size) < .1f,
                                $"{locale} {dpi} DPI open {open}: {control.GetType().Name} keeps its design font ({font.Size} vs {control.Font.Size})");
                        }
                        var pageTitle = descendants.OfType<System.Windows.Forms.Label>()
                            .First(label => Equals(label.Tag, "settings.page.title"));
                        Equal(true, Math.Abs(pageTitle.Font.Size - 14f * 96 / 72 * dpi / 96) < .1f,
                            $"settings heading scales once at {dpi} DPI (actual {pageTitle.Font.Size})");
                        Equal(true, pageTitle.Height >= pageTitle.Font.Height, "settings heading fits its row after showing");
                        form.Hide();
                        foreach (var font in rewrittenFonts) font.Dispose();
                    }
                    // Model Control.SetScaledFont disposing a control's restored Font on WM_DPICHANGED_BEFOREPARENT:
                    // SettingsForm must keep its own _designFonts master copy intact so restored fonts
                    // never read a disposed Font on subsequent opens.
                    var combo = descendants.First(control => control.AccessibleRole == System.Windows.Forms.AccessibleRole.ComboBox);
                    combo.Font.Dispose();
                    form.Show();
                    System.Windows.Forms.Application.DoEvents();
                    Equal(true, combo.Font.Height > 0 && combo.PreferredSize.Height > 0, $"{locale} {dpi} DPI: control keeps valid font after DPI scaling font disposal");
                    Equal(true, form.FontsMatchLayout, $"{locale} {dpi} DPI: design fonts stay intact after font disposal recovery");
                    form.Hide();
                    Equal(false, form.TopMost, "settings stay in the normal window band");
                    Equal(true, form.ShowInTaskbar, "settings remain reachable like a normal window");
                    Equal(
                        6,
                        descendants.Count(control => control.Tag is string tag && tag.StartsWith("settings.page.", StringComparison.Ordinal) && tag != "settings.page.title"),
                        $"{locale} {dpi} DPI {(constrained ? "constrained" : "default")} exposes six settings pages");
                    var viewport = descendants.Single(control => Equals(control.Tag, "settings.content"));
                    Equal(true, viewport.Width > 0 && viewport.Height > 0, "settings viewport remains usable");
                    Equal(
                        false,
                        descendants.OfType<System.Windows.Forms.Button>().Single(button => Equals(button.Tag, "settings.save")).Enabled,
                        "save is disabled for the untouched draft");
                    Equal(
                        true,
                        descendants
                            .Where(control => !string.IsNullOrWhiteSpace(control.Text)
                                && control is System.Windows.Forms.Label
                                    or System.Windows.Forms.ButtonBase
                                    or System.Windows.Forms.ComboBox)
                            .All(control => control.Font.Unit == GraphicsUnit.Pixel),
                        "settings text uses explicitly scaled pixel fonts without a second Windows DPI scale");
                    Equal(
                        true,
                        descendants.Where(control => control.Tag is string tag && tag.StartsWith("settings.page.", StringComparison.Ordinal) && tag != "settings.page.title")
                            .All(page => page.Parent is not null && page.Left >= 0 && page.Right <= page.Parent.ClientSize.Width),
                        "settings pages stay inside the content host");
                    if (constrained)
                    {
                        Equal(true, form.Width <= 992 && form.Height <= 688, "constrained settings fit the synthetic work area");
                    }
                }
            }
        }

        var syncCalls = 0;
        using var draft = new SettingsForm(
            new AppSettings
            {
                Locale = "en",
                EnabledProviders = ["claude", "codex"],
                EnableSub2ApiPool = true,
                PluginEnabled = new(StringComparer.Ordinal)
                {
                    ["zgstokenbar.metrics.system"] = true,
                    ["zgstokenbar.usage.codex-local"] = true,
                },
                EnableAnimations = true,
                WindowX = 27,
                WindowY = 41,
                TaskbarPosition = .4,
            },
            96,
            renderOnly: true,
            plugins: [AiGatewayTestPluginStatus(enabled: false)],
            syncCockpitAccounts: () =>
            {
                syncCalls++;
                return ValueTask.FromResult(new CockpitAccountsResult([new("antigravity", 5, 5)], [], 5, DateTimeOffset.UtcNow));
            });
        draft.Show();
        System.Windows.Forms.Application.DoEvents();
        LayoutControlTree(draft);
        var controls = DescendantControls(draft).ToArray();
        draft.SelectPageForRendering("providers");
        var syncAccounts = controls.Single(control => Equals(control.Tag, "settings.cockpit.sync"));
        PerformClick(syncAccounts);
        Equal(1, syncCalls, "the Modules button invokes the account sync directly");
        Equal(true, DescendantControls(syncAccounts.Parent!).Any(control => control.Text == "Synced 5 accounts"),
            "the sync result is shown in the same settings row");
        var pageKeys = new[] { "general", "providers", "notifications", "display", "advanced", "about" };
        for (var pass = 0; pass < 4; pass++)
        {
            foreach (var pageKey in pageKeys)
            {
                draft.SelectPageForRendering(pageKey);
                System.Windows.Forms.Application.DoEvents();
                Equal($"settings.page.{pageKey}", draft.ScrollViewport.Tag, "page switching updates the active viewport atomically");
                Equal(
                    1,
                    controls.Count(control => control.Tag is string tag
                        && tag.StartsWith("settings.page.", StringComparison.Ordinal)
                        && tag != "settings.page.title"
                        && control.Visible),
                    "page switching leaves exactly one visible page");
            }
        }
        Equal(
            6,
            controls.Count(control => Equals(control.Tag, "settings.scrollbar")),
            "every settings page uses the shared themed scrollbar");
        Equal(
            true,
            controls
                .Where(control => control.Tag is string tag
                    && tag.StartsWith("settings.page.", StringComparison.Ordinal)
                    && tag != "settings.page.title")
                .All(control => control is System.Windows.Forms.ScrollableControl { AutoScroll: false }),
            "settings pages do not expose the native scrollbar");
        draft.SelectPageForRendering("providers");
        System.Windows.Forms.Application.DoEvents();
        var providerScroll = draft.ScrollStateForAcceptance;
        Equal(true, providerScroll.Maximum > 0, "overflowing settings content has a bounded scroll range");
        Equal(true, providerScroll.ThemedBarVisible, "the themed scrollbar is visible only for overflowing content");
        draft.SetScrollOffsetForAcceptance(providerScroll.Maximum);
        Equal(
            providerScroll.Maximum,
            draft.ScrollStateForAcceptance.Offset,
            "the themed scrollbar reaches the end of the settings content");
        draft.SelectPageForRendering("general");
        draft.SelectPageForRendering("providers");
        Equal(0, draft.ScrollStateForAcceptance.Offset, "returning to a settings page resets it to the top");
        draft.SelectPageForRendering("general");
        var save = controls.OfType<System.Windows.Forms.Button>().Single(button => Equals(button.Tag, "settings.save"));
        var claude = controls.OfType<System.Windows.Forms.CheckBox>().Single(toggle => toggle.AccessibleName == "Claude");
        PerformClick(claude);
        Equal(false, claude.Checked, "Claude can be disabled independently");
        var codex = controls.OfType<System.Windows.Forms.CheckBox>().Single(toggle => toggle.AccessibleName == "Codex");
        var codexLocal = controls.OfType<System.Windows.Forms.CheckBox>()
            .Single(toggle => toggle.AccessibleName == "Codex local usage");
        var sub2Api = controls.OfType<System.Windows.Forms.CheckBox>()
            .Single(toggle => toggle.AccessibleName == "Sub2API pool");
        PerformClick(codex);
        Equal(false, codex.Checked, "Codex can be disabled when Claude is already off");
        Equal(false, codexLocal.Checked, "disabling Codex clears local usage in the draft");
        Equal(false, sub2Api.Checked, "disabling Codex clears Sub2API in the draft");
        Equal(false, codexLocal.Enabled, "local usage is unavailable while Codex is off");
        Equal(false, sub2Api.Enabled, "Sub2API is unavailable while Codex is off");
        PerformClick(codex);
        Equal(true, codexLocal.Checked, "re-enabling Codex restores local usage draft state");
        Equal(true, sub2Api.Checked, "re-enabling Codex restores Sub2API draft state");
        PerformClick(claude);
        Equal(false, save.Enabled, "restoring provider and dependency choices clears dirty state");

        var systemMetrics = controls.OfType<System.Windows.Forms.CheckBox>()
            .Single(toggle => toggle.AccessibleName == "System usage");
        PerformClick(systemMetrics);
        Equal(true, save.Enabled, "system usage has an independent module switch");
        PerformClick(systemMetrics);
        Equal(false, save.Enabled, "restoring system usage clears dirty state");

        var aiGateway = controls.OfType<System.Windows.Forms.CheckBox>()
            .Single(toggle => toggle.AccessibleName == "DeepSeek Harness");
        PerformClick(aiGateway);
        Equal(true, save.Enabled, "DeepSeek Harness has an independent module switch");
        PerformClick(aiGateway);
        Equal(false, save.Enabled, "restoring DeepSeek Harness clears dirty state");
        Equal(
            false,
            controls.OfType<System.Windows.Forms.TextBox>().Any(input =>
                input.Tag is string tag
                && tag.StartsWith("settings.plugin.zgstokenbar.provider.ai-gateway.secret.", StringComparison.Ordinal)),
            "DeepSeek Harness settings reuse Harness credentials and expose no secret field");
        Equal(
            false,
            controls.OfType<System.Windows.Forms.Button>().Any(button =>
                button.Tag is string tag
                && tag.StartsWith("settings.plugin.zgstokenbar.provider.ai-gateway.secret.", StringComparison.Ordinal)),
            "DeepSeek Harness settings expose no credential clear action");

        var animations = controls.OfType<System.Windows.Forms.CheckBox>().Single(toggle => toggle.AccessibleName == "Animation effects");
        PerformClick(animations);
        Equal(true, save.Enabled, "editing a setting enables Save");
        PerformClick(animations);
        Equal(false, save.Enabled, "restoring the original draft disables Save");


        Equal(false, controls.Any(control => control.Tag is string tag
            && (tag.StartsWith("economy.", StringComparison.Ordinal) || tag == "settings.economy.panel")),
            "settings contain no delegation status or management controls");

        PerformClick(animations);
        save.PerformClick();
        Equal(true, draft.ResultSettings is not null, "Save produces a complete settings draft");
        Equal(27, draft.ResultSettings?.WindowX, "Save preserves floating window X");
        Equal(41, draft.ResultSettings?.WindowY, "Save preserves floating window Y");
        Equal(.4, draft.ResultSettings?.TaskbarPosition, "Save preserves taskbar position");
    }

    static PluginStatus AiGatewayTestPluginStatus(bool enabled)
    {
        var manifest = new PluginManifest(
            1,
            PluginIdentity.Id,
            PluginIdentity.Version,
            1,
            0,
            PluginRuntime.Process,
            false,
            "ai-gateway",
            ["balance"],
            false,
            400,
            [])
        {
            DisplayName = "DeepSeek Harness",
            CredentialSlots = [],
        };
        using var plugin = new AiGatewayObserverPlugin();
        return new PluginStatus(
            manifest,
            enabled,
            0,
            new PluginHealth(
                PluginHealthCode.Unavailable,
                false,
                false,
                DateTimeOffset.UtcNow,
                "zgstokenbar.provider.ai-gateway.health.unavailable"),
            [],
            plugin.Describe().Settings);
    }

    static void LayoutControlTree(System.Windows.Forms.Control control)
    {
        control.CreateControl();
        control.PerformLayout();
        foreach (System.Windows.Forms.Control child in control.Controls)
        {
            LayoutControlTree(child);
        }
        control.PerformLayout();
    }

    static void PerformClick(System.Windows.Forms.Control control)
    {
        var onClick = control.GetType().GetMethod(
            "OnClick",
            System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic);
        onClick?.Invoke(control, [EventArgs.Empty]);
    }

    static IEnumerable<System.Windows.Forms.Control> DescendantControls(
        System.Windows.Forms.Control parent)
    {
        foreach (System.Windows.Forms.Control child in parent.Controls)
        {
            yield return child;
            foreach (var descendant in DescendantControls(child)) yield return descendant;
        }
    }

    static void TestCompactResetLabels()
    {
        var now = DateTimeOffset.Parse("2026-07-17T04:00:00Z");
        Equal("5h", QuotaDisplayFormatting.FormatWindowShort(new("primary", 0, null, TimeSpan.FromHours(5))), "five-hour display label");
        Equal("7d", QuotaDisplayFormatting.FormatWindowShort(new("1w", 0, null, TimeSpan.FromDays(7))), "weekly display label");
        Equal("30d", QuotaDisplayFormatting.FormatWindowShort(new("30d", 0, null, TimeSpan.FromDays(30))), "other display label");
        Equal("Fb", QuotaDisplayFormatting.FormatWindowTiny(new("Fable", 0, null, TimeSpan.FromDays(7))), "Fable Mini label");
        Equal("--", QuotaDisplayFormatting.FormatResetShort(null, now), "missing reset");
        Equal("now", QuotaDisplayFormatting.FormatResetShort(now - TimeSpan.FromMinutes(1), now), "elapsed reset");
        Equal("48m", QuotaDisplayFormatting.FormatResetShort(now + TimeSpan.FromMinutes(48), now), "minute reset");
        Equal("2h15m", QuotaDisplayFormatting.FormatResetShort(now + TimeSpan.FromHours(2) + TimeSpan.FromMinutes(15), now), "hour reset");
        Equal("1d2h", QuotaDisplayFormatting.FormatResetShort(now + TimeSpan.FromHours(26), now), "day reset");
        Equal("5d12h", QuotaDisplayFormatting.FormatResetShort(now + TimeSpan.FromDays(5) + TimeSpan.FromHours(12), now), "weekly reset");

        var weeklyReset = now.AddHours(22);
        var blockedFiveHour = new QuotaWindow("5h", 0, null, TimeSpan.FromHours(5));
        var exhaustedClaude = new QuotaCard(
            "claude.account",
            ProviderKind.Claude,
            "Claude",
            "Max",
            "#d97757",
            true,
            [
                blockedFiveHour,
                new QuotaWindow("1w", 100, weeklyReset, TimeSpan.FromDays(7)),
            ]);
        Equal(
            weeklyReset,
            QuotaDisplayFormatting.WeeklyBlockReset(exhaustedClaude, blockedFiveHour, now),
            "Claude five-hour window is blocked until exhausted weekly quota resets");
        Equal<DateTimeOffset?>(
            null,
            QuotaDisplayFormatting.WeeklyBlockReset(
                exhaustedClaude with
                {
                    Windows =
                    [
                        blockedFiveHour,
                        new QuotaWindow("1w", 99, weeklyReset, TimeSpan.FromDays(7)),
                    ],
                },
                blockedFiveHour,
                now),
            "available weekly quota does not block five-hour window");
        Equal<DateTimeOffset?>(
            null,
            QuotaDisplayFormatting.WeeklyBlockReset(
                exhaustedClaude with
                {
                    Windows =
                    [
                        blockedFiveHour,
                        new QuotaWindow("1w", 99, weeklyReset, TimeSpan.FromDays(7)),
                        new QuotaWindow("Fable", 100, weeklyReset, TimeSpan.FromDays(7)),
                    ],
                },
                blockedFiveHour,
                now),
            "Fable-only exhaustion does not block the general five-hour window");
        Equal<DateTimeOffset?>(
            null,
            QuotaDisplayFormatting.WeeklyBlockReset(
                exhaustedClaude,
                blockedFiveHour with { ResetsAt = now.AddHours(3) },
                now),
            "five-hour window with its own reset remains active");
    }

    static void TestQuotaMilestoneAlerts()
    {
        var fiveHourReset = DateTimeOffset.Parse("2026-07-17T09:00:00Z");
        var weekReset = DateTimeOffset.Parse("2026-07-23T00:00:00Z");
        var tracker = new QuotaMilestoneTracker(Snapshot(24, 49, fiveHourReset, weekReset));

        var first = tracker.Observe(Snapshot(26, 51, fiveHourReset, weekReset));
        Equal(2, first.Count, "independent milestone count");
        Equal("5h", first[0].WindowLabel, "five-hour alert label");
        Equal(25, first[0].Threshold, "five-hour threshold");
        Equal("1w", first[1].WindowLabel, "weekly alert label");
        Equal(50, first[1].Threshold, "weekly threshold");

        var jumped = tracker.Observe(Snapshot(77, 92, fiveHourReset, weekReset));
        Equal(2, jumped.Count, "jumped milestone count");
        Equal(75, jumped[0].Threshold, "highest five-hour crossed threshold");
        Equal(90, jumped[1].Threshold, "highest weekly crossed threshold");

        Equal(0, tracker.Observe(Snapshot(74, 89, fiveHourReset, weekReset)).Count, "falling usage does not alert");
        Equal(0, tracker.Observe(Snapshot(78, 93, fiveHourReset, weekReset)).Count, "crossed milestones do not repeat");

        var nextFiveHourReset = fiveHourReset.AddHours(5);
        Equal(0, tracker.Observe(Snapshot(4, 93, nextFiveHourReset, weekReset)).Count, "new cycle establishes a baseline");
        var rearmed = tracker.Observe(Snapshot(26, 93, nextFiveHourReset, weekReset));
        Equal(1, rearmed.Count, "new cycle rearms milestones");
        Equal(25, rearmed[0].Threshold, "rearmed threshold");

        var exhausted = tracker.Observe(Snapshot(100, 93, nextFiveHourReset, weekReset));
        Equal(1, exhausted.Count, "exhausted quota alert count");
        Equal(100, exhausted[0].Threshold, "exhausted quota threshold");
    }
}
