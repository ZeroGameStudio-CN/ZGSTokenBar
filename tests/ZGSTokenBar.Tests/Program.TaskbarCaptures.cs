using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.PluginSdk;

internal partial class Program
{
    static void RenderQuotaTokenEstimateCaptures(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        var now = DateTimeOffset.Parse("2026-08-23T16:00:00+08:00");
        var card = new QuotaCard(
            "codex.mid-cycle",
            ProviderKind.Codex,
            "Codex · 1",
            "pro",
            "#10a37f",
            true,
            [new QuotaWindow("7d", 62, now.AddDays(4), TimeSpan.FromDays(7))])
        {
            AccountHint = "q***w@example.test",
            CapturedAt = now,
        };
        var pace = new QuotaPaceEstimate(
            QuotaPaceStatus.ResetsBeforeExhaustion,
            new QuotaCyclePace(62, 12, .9, now.AddDays(5), true, 1.4),
            new QuotaRecentTrend(
                TimeSpan.FromHours(1),
                .9,
                now.AddDays(1).AddHours(15),
                false,
                QuotaTrendConfidence.Stable),
            TimeSpan.FromHours(1),
            now.AddMinutes(15));
        var content = new QuotaPopoverContent(
            card,
            card.Windows[0],
            null,
            now,
            pace,
            false,
            null,
            new CodexQuotaTokenSummary(
                card.Key,
                "7d",
                TimeSpan.FromDays(7).Ticks,
                1_575_299_235,
                null,
                null,
                0,
                true,
                976_685_526,
                62,
                true,
                true,
                5_000_000_000));
        using var providerLogo = LoadNativeAsset(
            "ZGSTokenBar.App.Assets.openai-official-ios-icon.png");
        using var resetClockIcon = LoadNativeAsset(
            "ZGSTokenBar.App.Assets.fluent-clock-20-regular.png");
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                using var popover = new QuotaPopoverForm();
                using var bitmap = popover.RenderForTest(
                    content,
                    NativeText.For(locale),
                    providerLogo,
                    resetClockIcon,
                    dpi,
                    now);
                var path = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"quota-token-current-used-{locale}-{dpi}dpi.png"));
                bitmap.Save(path, ImageFormat.Png);
                Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
            }
        }
    }

    static void RenderGrokHoverCapture(string outputDirectory)
    {
        var now = DateTimeOffset.Parse("2026-11-10T15:00:00Z", CultureInfo.InvariantCulture);
        var grok = new UsageProviderSnapshot(UsageProviderIds.Grok, "Grok", "#111111", 40,
        [
            new UsageAccountSnapshot("grok-account", "user@example.test", "SuperGrok", "billing",
                [new UsageWindow("credits", "Weekly", 18, now.AddDays(3), TimeSpan.FromDays(7))],
                null, null, [], UsageFreshness.Current, now, null),
        ]);
        using var form = new BarForm(
            new AppSettings { Locale = "zh-CN", UseTaskbarRings = true, EnableAnimations = false },
            TaskbarMiniCaptureSnapshot(true, 1),
            renderOnly: true,
            renderDpi: 192);
        form.SetUsageBoard(new UsageBoard([grok]));
        form.SetPluginMiniCards([new PluginMiniCardView(UsageProviderIds.Grok, "Grok", UsageProjection.MiniCard(grok, true), new Dictionary<string, string>(StringComparer.Ordinal))]);
        using var bitmap = form.RenderGlassRingPopoverForAcceptance(UsageProviderIds.Grok, 192, now);
        Equal(true, bitmap is not null, "the Grok ring hovers into the shared per-ring quota popover");
        var path = Path.Combine(outputDirectory, "glass-grok-hover-popover-192dpi.png");
        bitmap!.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderRingVariantsCapture(string outputDirectory)
    {
        static Image Asset(string name)
        {
            using var stream = typeof(BarForm).Assembly.GetManifestResourceStream("ZGSTokenBar.App.Assets." + name)
                ?? throw new InvalidOperationException("missing asset " + name);
            using var source = Image.FromStream(stream);
            return new Bitmap(source);
        }

        using var openAi = Asset("openai-official-ios-icon.png");
        using var claude = Asset("claude-icon-rounded.png");
        using var grokIcon = Asset("grok-official-icon.png");
        using var cursorIcon = Asset("cursor-official-icon.png");
        var rings = new[]
        {
            (Ring: new GlassDockRing(UsageProviderIds.Codex, "Codex", "a", 1, 13, null, null, "#10a37f"), Icon: (Image)openAi),
            (Ring: new GlassDockRing(UsageProviderIds.Codex, "Codex", "b", 2, 64, null, null, "#10a37f"), Icon: (Image)openAi),
            (Ring: new GlassDockRing(UsageProviderIds.Claude, "Claude", "c", 0, 52, null, null, "#d97757"), Icon: (Image)claude),
            (Ring: new GlassDockRing(UsageProviderIds.Grok, "Grok", "g", 0, 82, null, null, "#111111"), Icon: (Image)grokIcon),
        };
        var plan = GlassDockLayout.Plan(rings.Select(item => item.Ring).ToArray());
        var visuals = plan.Visible.Select(ring => new GlassDockItemVisual(ring, rings.First(item => ReferenceEquals(item.Ring, ring)).Icon, ring.Title, false)).ToArray();
        (GlassRingStyle Style, string Label)[] variants =
        [
            (GlassRingStyle.Watermark, "A  水印 26%"),
            (GlassRingStyle.WatermarkFaint, "B  水印 16%（更淡）"),
            (GlassRingStyle.WatermarkStrong, "C  水印 38%（更明显）"),
            (GlassRingStyle.IconPercentBelow, "D  图标在环内 + 百分比在环下（默认）"),
        ];
        const int scale = 2;
        const int labelWidth = 190;
        var rowHeight = GlassDockLayout.Height + 16;
        using var bitmap = new Bitmap((labelWidth + plan.Width * 2 + 40) * scale, (variants.Length * rowHeight + 30) * scale);
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(24, 24, 28));
        using var labelFont = new Font("Microsoft YaHei UI", 11f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var headerFont = new Font("Microsoft YaHei UI", 10f, FontStyle.Regular, GraphicsUnit.Pixel);
        using var labelBrush = new SolidBrush(Color.FromArgb(235, 240, 245));
        graphics.ScaleTransform(scale, scale);
        graphics.DrawString("深色任务栏", headerFont, labelBrush, labelWidth, 6);
        graphics.DrawString("浅色任务栏", headerFont, labelBrush, labelWidth + plan.Width + 20, 6);
        using var darkTaskbar = new SolidBrush(Color.FromArgb(32, 32, 32));
        using var lightTaskbar = new SolidBrush(Color.FromArgb(238, 240, 244));
        using var badgeFont = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        for (var index = 0; index < variants.Length; index++)
        {
            var top = 24 + index * rowHeight;
            graphics.DrawString(variants[index].Label, labelFont, labelBrush, 8, top + 14);
            for (var theme = 0; theme < 2; theme++)
            {
                var light = theme == 1;
                var left = labelWidth + theme * (plan.Width + 20);
                graphics.FillRectangle(light ? lightTaskbar : darkTaskbar, left - 6, top - 4, plan.Width + 12, GlassDockLayout.Height + 8);
                var state = graphics.Save();
                graphics.TranslateTransform(left, top);
                var scene = new GlassDockScene(light, plan.Width, 1f / scale, plan, visuals, false, false, null, false,
                    18, 46, 7, 13, false, 122.5, false, false, variants[index].Style);
                GlassDockPainter.Draw(graphics, scene, badgeFont);
                graphics.Restore(state);
            }
        }

        var path = Path.Combine(outputDirectory, "ring-variants.png");
        bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderIconRingSizeCapture(string outputDirectory)
    {
        static Image Asset(string name)
        {
            using var stream = typeof(BarForm).Assembly.GetManifestResourceStream("ZGSTokenBar.App.Assets." + name)
                ?? throw new InvalidOperationException("missing asset " + name);
            using var source = Image.FromStream(stream);
            return new Bitmap(source);
        }

        using var openAi = Asset("openai-official-ios-icon.png");
        using var claude = Asset("claude-icon-rounded.png");
        using var grokIcon = Asset("grok-official-icon.png");
        var rings = new[]
        {
            (Ring: new GlassDockRing(UsageProviderIds.Codex, "Codex", "a", 1, 4, null, null, "#10a37f"), Icon: (Image)openAi),
            (Ring: new GlassDockRing(UsageProviderIds.Codex, "Codex", "b", 2, 100, null, null, "#10a37f"), Icon: (Image)openAi),
            (Ring: new GlassDockRing(UsageProviderIds.Claude, "Claude", "c", 0, 52, null, null, "#d97757"), Icon: (Image)claude),
            (Ring: new GlassDockRing(UsageProviderIds.Grok, "Grok", "g", 0, 82, null, null, "#111111"), Icon: (Image)grokIcon),
        };
        var plan = GlassDockLayout.Plan(rings.Select(item => item.Ring).ToArray());
        var visuals = plan.Visible.Select(ring => new GlassDockItemVisual(ring, rings.First(item => ReferenceEquals(item.Ring, ring)).Icon, ring.Title, false)).ToArray();
        (float Ring, float Label, string Name)[] combos =
        [
            (27f, 9.5f, "1  环 27 / 字 9.5"),
            (25f, 10f, "2  环 25 / 字 10（默认）"),
            (24f, 10.5f, "3  环 24 / 字 10.5"),
        ];
        const int scale = 2;
        const int labelWidth = 170;
        var rowHeight = GlassDockLayout.Height + 16;
        using var bitmap = new Bitmap((labelWidth + plan.Width * 2 + 40) * scale, (combos.Length * rowHeight + 30) * scale);
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(24, 24, 28));
        using var labelFont = new Font("Microsoft YaHei UI", 11f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var labelBrush = new SolidBrush(Color.FromArgb(235, 240, 245));
        using var darkTaskbar = new SolidBrush(Color.FromArgb(32, 32, 32));
        using var lightTaskbar = new SolidBrush(Color.FromArgb(238, 240, 244));
        using var badgeFont = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        graphics.ScaleTransform(scale, scale);
        for (var index = 0; index < combos.Length; index++)
        {
            var top = 20 + index * rowHeight;
            graphics.DrawString(combos[index].Name, labelFont, labelBrush, 8, top + 14);
            for (var theme = 0; theme < 2; theme++)
            {
                var light = theme == 1;
                var left = labelWidth + theme * (plan.Width + 20);
                graphics.FillRectangle(light ? lightTaskbar : darkTaskbar, left - 6, top - 4, plan.Width + 12, GlassDockLayout.Height + 8);
                var state = graphics.Save();
                graphics.TranslateTransform(left, top);
                var scene = new GlassDockScene(light, plan.Width, 1f / scale, plan, visuals, false, false, null, false,
                    18, 46, 7, 13, false, 122.5, false, false, GlassRingStyle.IconPercentBelow, combos[index].Ring, combos[index].Label, GlassPercentPosition.Above);
                GlassDockPainter.Draw(graphics, scene, badgeFont);
                graphics.Restore(state);
            }
        }

        var path = Path.Combine(outputDirectory, "d-sizes.png");
        bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderPercentPositionCapture(string outputDirectory)
    {
        static Image Asset(string name)
        {
            using var stream = typeof(BarForm).Assembly.GetManifestResourceStream("ZGSTokenBar.App.Assets." + name)
                ?? throw new InvalidOperationException("missing asset " + name);
            using var source = Image.FromStream(stream);
            return new Bitmap(source);
        }

        using var openAi = Asset("openai-official-ios-icon.png");
        using var claude = Asset("claude-icon-rounded.png");
        using var grokIcon = Asset("grok-official-icon.png");
        (string Name, (GlassDockRing Ring, Image Icon)[] Rings)[] sets =
        [
            ("低值", [
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "a", 1, 4, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "b", 2, 12, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "c", 3, 0, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Claude, "Claude", "d", 0, 9, null, null, "#d97757"), claude),
            ]),
            ("高值", [
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "e", 1, 100, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "f", 2, 74, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Claude, "Claude", "g", 0, 52, null, null, "#d97757"), claude),
                (new GlassDockRing(UsageProviderIds.Grok, "Grok", "h", 0, 82, null, null, "#111111"), grokIcon),
            ]),
        ];
        (GlassPercentPosition Position, float Ring, float Label, string Name)[] layouts =
        [
            (GlassPercentPosition.Below, GlassDockPainter.StackedIconRingSize, GlassDockPainter.StackedLabelSize, "A  环下居中（环 25）"),
            (GlassPercentPosition.BottomLeft, GlassDockPainter.DefaultIconRingSize, GlassDockPainter.DefaultLabelSize, "B  环左下角（环 26，默认）"),
        ];
        const int scale = 3;
        const int labelWidth = 190;
        var plan0 = GlassDockLayout.Plan(sets[0].Rings.Select(item => item.Ring).ToArray());
        var rowHeight = GlassDockLayout.Height + 14;
        using var bitmap = new Bitmap((labelWidth + (plan0.Width + 24) * sets.Length + 10) * scale, (layouts.Length * rowHeight + 34) * scale);
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(24, 24, 28));
        using var labelFont = new Font("Microsoft YaHei UI", 11f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var labelBrush = new SolidBrush(Color.FromArgb(235, 240, 245));
        using var taskbar = new SolidBrush(Color.FromArgb(32, 32, 32));
        using var badgeFont = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        graphics.ScaleTransform(scale, scale);
        for (var set = 0; set < sets.Length; set++)
            graphics.DrawString(sets[set].Name, labelFont, labelBrush, labelWidth + set * (plan0.Width + 24), 6);
        for (var row = 0; row < layouts.Length; row++)
        {
            var top = 26 + row * rowHeight;
            graphics.DrawString(layouts[row].Name, labelFont, labelBrush, 8, top + 14);
            for (var set = 0; set < sets.Length; set++)
            {
                var rings = sets[set].Rings;
                var plan = GlassDockLayout.Plan(rings.Select(item => item.Ring).ToArray());
                var visuals = plan.Visible.Select(ring => new GlassDockItemVisual(ring, rings.First(item => ReferenceEquals(item.Ring, ring)).Icon, ring.Title, false)).ToArray();
                var left = labelWidth + set * (plan0.Width + 24);
                graphics.FillRectangle(taskbar, left - 6, top - 4, plan.Width + 12, GlassDockLayout.Height + 8);
                var state = graphics.Save();
                graphics.TranslateTransform(left, top);
                var scene = new GlassDockScene(false, plan.Width, 1f / scale, plan, visuals, false, false, null, false,
                    18, 46, 7, 13, false, 122.5, false, false, GlassRingStyle.IconPercentBelow, layouts[row].Ring, layouts[row].Label, layouts[row].Position);
                GlassDockPainter.Draw(graphics, scene, badgeFont);
                graphics.Restore(state);
            }
        }

        var path = Path.Combine(outputDirectory, "pct-position.png");
        bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderChipOptionsCapture(string outputDirectory)
    {
        static Image Asset(string name)
        {
            using var stream = typeof(BarForm).Assembly.GetManifestResourceStream("ZGSTokenBar.App.Assets." + name)
                ?? throw new InvalidOperationException("missing asset " + name);
            using var source = Image.FromStream(stream);
            return new Bitmap(source);
        }

        using var openAi = Asset("openai-official-ios-icon.png");
        using var claude = Asset("claude-icon-rounded.png");
        using var grokIcon = Asset("grok-official-icon.png");
        (string Name, (GlassDockRing Ring, Image Icon)[] Rings)[] sets =
        [
            ("低值", [
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "a", 1, 4, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "b", 2, 12, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "c", 3, 0, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Claude, "Claude", "d", 0, 9, null, null, "#d97757"), claude),
            ]),
            ("高值", [
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "e", 1, 100, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Codex, "Codex", "f", 2, 74, null, null, "#10a37f"), openAi),
                (new GlassDockRing(UsageProviderIds.Claude, "Claude", "g", 0, 52, null, null, "#d97757"), claude),
                (new GlassDockRing(UsageProviderIds.Grok, "Grok", "h", 0, 82, null, null, "#111111"), grokIcon),
            ]),
        ];
        var shipped = GlassDockPainter.ChipStyle;
        var layouts = GlassDockPainter.ChipStyleOptions
            .Select(style => (Position: GlassPercentPosition.BottomLeft, Ring: GlassDockPainter.DefaultIconRingSize, Label: GlassDockPainter.DefaultLabelSize,
                Name: style.Name + (ReferenceEquals(style, shipped) ? "（默认）" : ""), Style: style))
            .ToArray();
        const int scale = 3;
        const int labelWidth = 250;
        var plan0 = GlassDockLayout.Plan(sets[0].Rings.Select(item => item.Ring).ToArray());
        var rowHeight = GlassDockLayout.Height + 14;
        using var bitmap = new Bitmap((labelWidth + (plan0.Width + 24) * sets.Length + 10) * scale, (layouts.Length * rowHeight + 34) * scale);
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(24, 24, 28));
        using var labelFont = new Font("Microsoft YaHei UI", 11f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var labelBrush = new SolidBrush(Color.FromArgb(235, 240, 245));
        using var taskbar = new SolidBrush(Color.FromArgb(32, 32, 32));
        using var badgeFont = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        graphics.ScaleTransform(scale, scale);
        for (var set = 0; set < sets.Length; set++)
            graphics.DrawString(sets[set].Name, labelFont, labelBrush, labelWidth + set * (plan0.Width + 24), 6);
        for (var row = 0; row < layouts.Length; row++)
        {
            var top = 26 + row * rowHeight;
            graphics.DrawString(layouts[row].Name, labelFont, labelBrush, 8, top + 14);
            for (var set = 0; set < sets.Length; set++)
            {
                var rings = sets[set].Rings;
                var plan = GlassDockLayout.Plan(rings.Select(item => item.Ring).ToArray());
                var visuals = plan.Visible.Select(ring => new GlassDockItemVisual(ring, rings.First(item => ReferenceEquals(item.Ring, ring)).Icon, ring.Title, false)).ToArray();
                var left = labelWidth + set * (plan0.Width + 24);
                graphics.FillRectangle(taskbar, left - 6, top - 4, plan.Width + 12, GlassDockLayout.Height + 8);
                var state = graphics.Save();
                graphics.TranslateTransform(left, top);
                GlassDockPainter.ChipStyle = layouts[row].Style;
                var scene = new GlassDockScene(false, plan.Width, 1f / scale, plan, visuals, false, false, null, false,
                    18, 46, 7, 13, false, 122.5, false, false, GlassRingStyle.IconPercentBelow, layouts[row].Ring, layouts[row].Label, layouts[row].Position);
                GlassDockPainter.Draw(graphics, scene, badgeFont);
                graphics.Restore(state);
            }
        }

        GlassDockPainter.ChipStyle = shipped;
        var path = Path.Combine(outputDirectory, "chip-options.png");
        bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderUsageBoardCapture(string outputDirectory)
    {
        var reset = DateTimeOffset.Now.AddDays(2).AddHours(5);
        UsageAccountSnapshot Account(string label, double used, string plan, UsageLedger? ledger = null) => new(
            label, label, plan, "sample",
            [new UsageWindow("weekly", "每周", used, reset, TimeSpan.FromDays(7))],
            null, ledger, [], UsageFreshness.Current, DateTimeOffset.Now, null);
        var ledger = new UsageLedger(new UsageLedgerPeriod(1_240_000, 0.42m), new UsageLedgerPeriod(8_400_000, 2.1m), new UsageLedgerPeriod(24_000_000, 6.4m));
        UsageProviderSnapshot Provider(string id, params UsageAccountSnapshot[] accounts)
        {
            var definition = ProviderCatalog.Find(id)!;
            return new UsageProviderSnapshot(definition.Id, definition.DisplayName, definition.Accent, definition.Order, accounts);
        }
        var board = new UsageBoard(
        [
            Provider(UsageProviderIds.Grok, Account("ada@example.com", 18, "SuperGrok", ledger), Account("work@example.com", 62, "SuperGrok")),
            Provider(UsageProviderIds.Cursor, Account("Cursor", 91, "Pro")),
            Provider(UsageProviderIds.Antigravity, Account("Antigravity", 40, "Free")),
        ]);
        const float scale = 2f;
        var images = new List<Bitmap>();
        foreach (var light in new[] { false, true })
        {
            using var form = new UsageBoardForm(scale, true, light, null, null);
            form.ShowBoard(board);
            var bitmap = new Bitmap(form.ClientSize.Width, form.ClientSize.Height);
            form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, form.ClientSize));
            images.Add(bitmap);
        }
        using var sheet = new Bitmap(images.Sum(image => image.Width) + 60, images.Max(image => image.Height) + 40);
        using (var graphics = Graphics.FromImage(sheet))
        {
            graphics.Clear(Color.FromArgb(52, 56, 64));
            var x = 20;
            foreach (var image in images)
            {
                graphics.DrawImage(image, x, 20);
                x += image.Width + 20;
            }
        }
        foreach (var image in images) image.Dispose();
        var path = Path.Combine(outputDirectory, "usage-board-192dpi.png");
        sheet.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {sheet.Width}x{sheet.Height}");
    }

    static void RenderRouterGlyphCaptures(string outputDirectory)
    {
        (string State, long Queued)[] states = [("unknown", 0), ("unknown", 2), ("waiting", 0), ("attention", 0), ("running", 0), ("running", 1), ("idle", 0), ("offline", 0)];
        const int scale = 4;
        var cell = GlassDockLayout.MonitorSize;
        using var bitmap = new Bitmap(states.Length * (cell + 6) * scale, (cell + 6) * scale);
        using var graphics = Graphics.FromImage(bitmap);
        graphics.Clear(Color.FromArgb(32, 33, 40));
        graphics.ScaleTransform(scale, scale);
        using var badgeFont = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
        using var guide = new Pen(Color.FromArgb(60, 255, 255, 255), 1f / scale);
        for (var index = 0; index < states.Length; index++)
        {
            var bounds = new RectangleF(3 + index * (cell + 6), 3, cell, cell);
            graphics.DrawLine(guide, bounds.Left + bounds.Width / 2, bounds.Top, bounds.Left + bounds.Width / 2, bounds.Bottom);
            graphics.DrawLine(guide, bounds.Left, bounds.Top + bounds.Height / 2, bounds.Right, bounds.Top + bounds.Height / 2);
            var card = new MiniCardContribution("card.router", MiniAreaIds.Router, "router", ContributionKind.Metric, 0, "Router", "router.icon", "accent.router",
                [new("router.state", new("text", Text: states[index].State), states[index].State), new("router.queued", new("integer", Integer: states[index].Queued))]);
            RouterCardRenderer.Draw(graphics, bounds, card, badgeFont, collapsed: true);
        }

        var path = Path.Combine(outputDirectory, "router-glyph-states-4x.png");
        bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
    }

    static void RenderRateSessionsCapture(string outputDirectory)
    {
        var at = DateTimeOffset.UtcNow;
        CodexConversationTurn Turn(int index, string title, string model, string effort, long output, double elapsed, bool completed, double measured, double estimated) =>
            new($"session-{index:0000}", $"turn-{index}", model, effort, at.AddSeconds(-elapsed), at, output, elapsed, completed, true)
            {
                Title = title,
                LiveRate = measured + estimated > 0 ? new ConversationOutputRate($"session-{index:0000}", $"turn-{index}", measured, estimated) : null,
            };
        var turns = new[]
        {
            Turn(1, "重构 Glass dock 渲染与图标缓存", "gpt-5.5", "high", 18_420, 312, false, 61.4, 0),
            Turn(2, "Fix provider refresh cadence for very long conversation titles", "gpt-5.5", "medium", 7_210, 95, false, 0, 38.2),
            Turn(3, "Steam 发布说明草稿", "gpt-5.5-mini", "low", 2_930, 41, false, 12.5, 0),
            Turn(4, "已结束的会话", "gpt-5.5", "high", 40_100, 600, true, 0, 0),
        };
        var live = new LiveOutputRate(at, 112.1, 73.9, 38.2, 2, 1, 4, 0)
        {
            RecordedAt = at,
            Conversations = turns.Where(turn => turn.LiveRate is not null).Select(turn => turn.LiveRate!).ToArray(),
        };
        var snapshot = new SystemUsageSnapshot(18, 32UL << 30, 32UL << 30, 64UL << 30, 12, "3D", 2, 16, at)
        {
            NetworkReceiveBytesPerSecond = 1.5 * 1024 * 1024, NetworkSendBytesPerSecond = 96 * 1024, NetworkInterfaces = 1,
            NetworkHistory = new(at.AddDays(-2), 32_000_000_000, 12_000_000_000, at, false),
            LiveRate = live, ObservedOutputTokensPerSecond = live.RecordedTotal, OutputRateCapturedAt = at, CumulativeTokens = 642_203_161_989,
        };
        foreach (var (name, rows) in new (string Name, IReadOnlyList<CodexConversationTurn> Rows)[] { ("active", turns), ("empty", Array.Empty<CodexConversationTurn>()) })
        {
            using var popover = new SystemUsagePopoverForm();
            using var bitmap = popover.RenderForTest(new SystemUsagePopoverContent(snapshot, false, true) { Conversations = rows },
                NativeText.For("zh-CN"), QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette), 192);
            var path = Path.Combine(outputDirectory, $"rates-sessions-{name}.png");
            bitmap.Save(path, System.Drawing.Imaging.ImageFormat.Png);
            Console.WriteLine($"{path} rows={popover.SessionRowCountForAcceptance} {bitmap.Width}x{bitmap.Height}");
        }
    }

    static void RenderGlassOverflowCaptures(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        RenderRouterGlyphCaptures(outputDirectory);
        RenderGrokHoverCapture(outputDirectory);
        RenderRingVariantsCapture(outputDirectory);
        RenderIconRingSizeCapture(outputDirectory);
        RenderRateSessionsCapture(outputDirectory);
        RenderPercentPositionCapture(outputDirectory);
        RenderUsageBoardCapture(outputDirectory);
        RenderChipOptionsCapture(outputDirectory);
        var overflowAccounts = Enumerable.Range(1, 4)
            .Select(index => new CodexAccountInfo($"account-{index}", $"user{index}@example.test", "pro", index == 1))
            .ToArray();
        var overflowSnapshot = TaskbarMiniCaptureSnapshot(true, 4);
        using var overflowForm = new BarForm(
            new AppSettings { Locale = "zh-CN", UseTaskbarRings = true, EnableAnimations = false, GlassDockMaxRings = 3 },
            overflowSnapshot,
            renderOnly: true,
            renderDpi: 192,
            codexAccounts: overflowAccounts);
        overflowForm.CreateControl();
        var collapsedWidth = overflowForm.ClientSize.Width;
        foreach (var expanded in new[] { false, true })
        {
            overflowForm.SetGlassExpandedForAcceptance(expanded);
            using var overflowBitmap = new Bitmap(overflowForm.ClientSize.Width, overflowForm.ClientSize.Height, PixelFormat.Format32bppPArgb);
            overflowForm.DrawToBitmap(overflowBitmap, new Rectangle(Point.Empty, overflowBitmap.Size));
            var overflowPath = Path.GetFullPath(Path.Combine(
                outputDirectory,
                $"taskbar-glass-overflow-{(expanded ? "expanded" : "collapsed")}-192dpi.png"));
            overflowBitmap.Save(overflowPath, ImageFormat.Png);
            Console.WriteLine($"{overflowPath} {overflowBitmap.Width}x{overflowBitmap.Height}");
        }
        if (overflowForm.ClientSize.Width <= collapsedWidth) throw new InvalidOperationException("+N expansion widens the glass dock");
    }

    static void RenderTaskbarMiniCaptures(string outputDirectory, bool smoke = false)
    {
        RenderGlassOverflowCaptures(outputDirectory);
        LiveMetricTests.Render(outputDirectory);
        Directory.CreateDirectory(outputDirectory);
        var systemUsage = new SystemUsageSnapshot(
            78,
            42UL * 1_073_741_824,
            22UL * 1_073_741_824,
            64UL * 1_073_741_824,
            41,
            "3D",
            6,
            32,
            DateTimeOffset.Parse("2026-08-03T14:02:03+08:00"))
        {
            DiskActivePercent = 68,
            DiskReadBytesPerSecond = 125 * 1_048_576d,
            DiskWriteBytesPerSecond = 12 * 1_048_576d,
            TopProcesses =
            [
                new SystemProcessUsage("Unity", 3, 31, 5UL * 1_073_741_824, 38),
                new SystemProcessUsage("chrome", 12, 18, 3_382_312_960, 24),
                new SystemProcessUsage("Code", 7, 12, 1_932_735_283, 3),
                new SystemProcessUsage("MsMpEng", 1, 8, 734_003_200, 0),
                new SystemProcessUsage("SearchHost", 2, null, 398_458_880, 0),
            ],
        };
        var codexAccounts = new[]
        {
            new CodexAccountInfo("account-current", "current@example.test", "pro", true),
            new CodexAccountInfo("account-second", "second@example.test", "pro", false),
            new CodexAccountInfo("account-plus", "plus@example.test", "plus", false),
            new CodexAccountInfo("account-plus-second", "plus-second@example.test", "plus", false),
            new CodexAccountInfo("account-key", null, "api_key", false),
            new CodexAccountInfo("account-key-second", null, "api_key", false),
            new CodexAccountInfo("account-free", "free@example.test", "free", false),
        };
        var primaryScenarios = smoke
            ? new[]
            {
                (Name: "claude-and-two-codex", IncludeClaude: true, CodexCount: 2),
                (Name: "four-codex-only", IncludeClaude: false, CodexCount: 4),
            }
            : new[]
            {
                (Name: "claude-and-two-codex", IncludeClaude: true, CodexCount: 2),
                (Name: "two-codex-only", IncludeClaude: false, CodexCount: 2),
                (Name: "three-codex-only", IncludeClaude: false, CodexCount: 3),
                (Name: "four-codex-only", IncludeClaude: false, CodexCount: 4),
            };
        foreach (var scenario in primaryScenarios)
        {
            var snapshot = TaskbarMiniCaptureSnapshot(scenario.IncludeClaude, scenario.CodexCount);
            foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
            {
                IEnumerable<string> paletteIds = !smoke && scenario.Name == "two-codex-only" && locale == "en"
                    ? QuotaBackgroundPalette.All.Select(theme => theme.Id)
                    : [AppSettings.DefaultBackgroundPalette];
                foreach (var paletteId in paletteIds)
                {
                    IEnumerable<int> dpis = scenario.IncludeClaude
                        && locale == "zh-CN"
                        && paletteId == AppSettings.DefaultBackgroundPalette
                            ? (smoke ? [96, 192] : [96, 144, 192])
                            : [192];
                    foreach (var dpi in dpis)
                    {
                        var settings = new AppSettings
                        {
                            Locale = locale,
                            UseTaskbarRings = true,
                            EnableAnimations = false,
                            BackgroundPalette = paletteId,
                        };
                        using var form = new BarForm(
                            settings,
                            snapshot,
                            renderOnly: true,
                            renderDpi: dpi,
                            codexAccounts: codexAccounts);
                        form.SetQuotaPaceEstimates(snapshot.Cards
                            .SelectMany(card => card.Windows.Select(window => new
                            {
                                Key = QuotaPaceTracker.SeriesKey(card, window),
                                Estimate = new QuotaPaceEstimate(
                                    QuotaPaceStatus.Learning,
                                    window.UsedPercent is { } used
                                        ? new QuotaCyclePace(Math.Max(0, used - 8), 8)
                                        : null),
                            }))
                            .ToDictionary(item => item.Key, item => item.Estimate, StringComparer.Ordinal));
                        form.SetSystemUsage(systemUsage);
                        form.CreateControl();
                        using var bitmap = new Bitmap(
                            form.ClientSize.Width,
                            form.ClientSize.Height,
                            PixelFormat.Format32bppPArgb);
                        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                        Equal(
                            true,
                            form.ClientSize.Width <= (int)Math.Round(GlassDockLayout.Width * dpi / 96d),
                            $"{scenario.CodexCount}-account glass dock width stays bounded");
                        Equal(
                            (int)Math.Round(GlassDockLayout.Height * dpi / 96d),
                            form.ClientSize.Height,
                            $"{scenario.CodexCount}-account glass dock height stays fixed");
                        var localeSuffix = locale == "en" ? string.Empty : "-zh-CN";
                        var paletteSuffix = paletteId == AppSettings.DefaultBackgroundPalette
                            ? string.Empty
                            : $"-{paletteId}";
                        var path = Path.GetFullPath(Path.Combine(
                            outputDirectory,
                            $"taskbar-mini-{scenario.Name}{localeSuffix}{paletteSuffix}-{dpi}dpi.png"));
                        bitmap.Save(path, ImageFormat.Png);
                        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} palette={paletteId}");
                    }
                }
            }
        }

        foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
        {
            var snapshot = TaskbarMiniCaptureSnapshot(includeClaude: true);
            using var form = new BarForm(
                new AppSettings
                {
                    Locale = "zh-CN",
                    UseTaskbarRings = true,
                    EnableAnimations = false,
                    MiniAreaOrder = [
                        MiniAreaIds.SystemMetrics,
                        MiniAreaIds.Codex,
                        MiniAreaIds.Claude,
                    ],
                },
                snapshot,
                renderOnly: true,
                renderDpi: dpi,
                codexAccounts: codexAccounts);
            form.SetSystemUsage(systemUsage);
            form.CreateControl();
            using var bitmap = new Bitmap(
                form.ClientSize.Width,
                form.ClientSize.Height,
                PixelFormat.Format32bppPArgb);
            form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var path = Path.GetFullPath(Path.Combine(
                outputDirectory,
                $"taskbar-mini-system-first-zh-CN-{dpi}dpi.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} system=first");
        }

        var aiGatewayNow = DateTimeOffset.Parse("2026-08-14T15:00:00+08:00");
        var aiGatewayCard = new QuotaCard(
            "ai-gateway.balance",
            ProviderKind.AiGateway,
            "AI 网关",
            null,
            "#8b5cf6",
            true,
            [new QuotaWindow("AI", null, null, TimeSpan.Zero)])
        {
            CapturedAt = aiGatewayNow,
            IsService = true,
            Balance = new AiGatewayBalance(
                AiGatewayBalanceStatus.Available,
                "CNY",
                42.36m,
                42.36m,
                0m,
                aiGatewayNow),
        };
        var aiGatewayUsage = new AiGatewayUsageSummary(
            "CNY",
            AiGatewayBalanceStatus.Available,
            new AiGatewayUsagePeriod(8, 7_000, 1_500, 8_500, 5_600, 1_400, 0, 80m, 0.0043m),
            new AiGatewayUsagePeriod(91, 120_000, 24_000, 144_000, 98_000, 20_000, 2_000, 83.05m, 0.0723m),
            aiGatewayNow);
        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
            {
                foreach (var collapsed in smoke ? new[] { false } : new[] { false, true })
                {
                    var settings = new AppSettings
                    {
                        Locale = locale,
                        UseTaskbarRings = true,
                        EnableAnimations = false,
                        MiniAreaLayouts = collapsed
                            ? new(StringComparer.Ordinal) { [MiniAreaIds.AiGateway] = new(true) }
                            : new(StringComparer.Ordinal),
                    };
                    using var form = new BarForm(
                        settings,
                        new QuotaSnapshot(
                            [aiGatewayCard],
                            [new ProviderHealth(ProviderKind.AiGateway, true, "current", ProviderHealthCode.Current)],
                            aiGatewayNow),
                        renderOnly: true,
                        renderDpi: dpi,
                        activeProviders: new HashSet<ProviderKind> { ProviderKind.AiGateway });
                    form.CreateControl();
                    using var bitmap = new Bitmap(
                        form.ClientSize.Width,
                        form.ClientSize.Height,
                        PixelFormat.Format32bppPArgb);
                    form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                    var collapseSuffix = collapsed ? "-collapsed" : string.Empty;
                    var path = Path.GetFullPath(Path.Combine(
                        outputDirectory,
                        $"taskbar-mini-ai-gateway-{locale}{collapseSuffix}-{dpi}dpi.png"));
                    bitmap.Save(path, ImageFormat.Png);
                    Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service=ai-gateway collapsed={collapsed}");
                }
            }
        }

        var sub2ApiCard = new QuotaCard(
            "codex.sub2api",
            ProviderKind.Codex,
            "API · 5",
            "API key",
            "#10a37f",
            true,
            [new QuotaWindow("API", null, null, TimeSpan.Zero)])
        {
            CapturedAt = aiGatewayNow,
            IsService = true,
            ServiceCount = 5,
            ServiceDisplayName = "sub2api",
            Sub2ApiPool = new Sub2ApiPoolAvailability(
                Sub2ApiPoolStatus.Available,
                4,
                12,
                0,
                0,
                4,
                4,
                aiGatewayNow),
            Sub2ApiUsage = new Sub2ApiUsageSummary(
                Sub2ApiUsageStatus.Available,
                19,
                1200,
                340,
                0,
                80,
                1540,
                2430,
                120000,
                34000,
                0,
                8000,
                154000,
                aiGatewayNow),
            Sub2ApiQuota = new Sub2ApiQuotaSummary(
                Sub2ApiQuotaStatus.Available,
                5,
                null,
                null,
                null,
                5,
                60,
                3,
                aiGatewayNow),
            Sub2ApiAccountAvailability = new Sub2ApiAccountAvailabilitySummary(
                Sub2ApiQuotaStatus.Available,
                Sub2ApiAccountAvailabilityCoverage.Complete,
                5,
                5,
                64,
                3.2,
                [
                    new Sub2ApiAccountAvailabilityEntry(1, Sub2ApiAccountAvailabilityState.Available, 92),
                    new Sub2ApiAccountAvailabilityEntry(2, Sub2ApiAccountAvailabilityState.Available, 77),
                    new Sub2ApiAccountAvailabilityEntry(3, Sub2ApiAccountAvailabilityState.Available, 64),
                    new Sub2ApiAccountAvailabilityEntry(4, Sub2ApiAccountAvailabilityState.Available, 51),
                    new Sub2ApiAccountAvailabilityEntry(5, Sub2ApiAccountAvailabilityState.Available, 36),
                ],
                aiGatewayNow),
        };
        var partialSub2ApiCard = sub2ApiCard with
        {
            Sub2ApiAccountAvailability = new Sub2ApiAccountAvailabilitySummary(
                Sub2ApiQuotaStatus.Available,
                Sub2ApiAccountAvailabilityCoverage.Partial,
                5,
                4,
                null,
                null,
                [
                    new Sub2ApiAccountAvailabilityEntry(1, Sub2ApiAccountAvailabilityState.Available, 92),
                    new Sub2ApiAccountAvailabilityEntry(2, Sub2ApiAccountAvailabilityState.Available, 77),
                    new Sub2ApiAccountAvailabilityEntry(3, Sub2ApiAccountAvailabilityState.Available, 64),
                    new Sub2ApiAccountAvailabilityEntry(4, Sub2ApiAccountAvailabilityState.Available, 51),
                    new Sub2ApiAccountAvailabilityEntry(5, Sub2ApiAccountAvailabilityState.Unavailable, null),
                ],
                aiGatewayNow),
        };
        var knownNoneSub2ApiCard = sub2ApiCard with
        {
            Sub2ApiAccountAvailability = new Sub2ApiAccountAvailabilitySummary(
                Sub2ApiQuotaStatus.Available,
                Sub2ApiAccountAvailabilityCoverage.None,
                5,
                0,
                null,
                null,
                [
                    new Sub2ApiAccountAvailabilityEntry(1, Sub2ApiAccountAvailabilityState.Unavailable, null),
                    new Sub2ApiAccountAvailabilityEntry(2, Sub2ApiAccountAvailabilityState.Unavailable, null),
                    new Sub2ApiAccountAvailabilityEntry(3, Sub2ApiAccountAvailabilityState.Unavailable, null),
                    new Sub2ApiAccountAvailabilityEntry(4, Sub2ApiAccountAvailabilityState.Unavailable, null),
                    new Sub2ApiAccountAvailabilityEntry(5, Sub2ApiAccountAvailabilityState.Unavailable, null),
                ],
                aiGatewayNow),
        };
        var unavailableSub2ApiCard = sub2ApiCard with
        {
            Sub2ApiAccountAvailability = new Sub2ApiAccountAvailabilitySummary(
                Sub2ApiQuotaStatus.Unavailable,
                Sub2ApiAccountAvailabilityCoverage.None,
                null,
                null,
                null,
                null,
                null,
                null),
            Sub2ApiQuota = null,
            Sub2ApiUsage = null,
            Sub2ApiPool = null,
        };
        var legacySub2ApiCard = sub2ApiCard with { Sub2ApiAccountAvailability = null };
        var genericApiCard = new QuotaCard(
            "codex.generic-api",
            ProviderKind.Codex,
            "API · 1",
            "API key",
            "#10a37f",
            true,
            [new QuotaWindow("API", null, null, TimeSpan.Zero)])
        {
            CapturedAt = aiGatewayNow,
            IsService = true,
            ServiceCount = 1,
            ServiceDisplayName = "other-api",
        };
        void RenderSub2ApiMiniScenarios()
        {
            var scenarios = new[]
            {
                (Name: "complete", Card: sub2ApiCard),
                (Name: "partial", Card: partialSub2ApiCard),
                (Name: "known-none", Card: knownNoneSub2ApiCard),
                (Name: "unavailable", Card: unavailableSub2ApiCard),
                (Name: "legacy-complete", Card: legacySub2ApiCard),
                (Name: "generic-api", Card: genericApiCard),
            };
            foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
            {
                foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 144, 192 })
                {
                    foreach (var scenario in smoke ? scenarios.Take(1) : scenarios)
                    {
                        using var form = new BarForm(
                            new AppSettings
                            {
                                Locale = locale,
                                EnableAnimations = false,
                            },
                            new QuotaSnapshot(
                                [scenario.Card],
                                [new ProviderHealth(ProviderKind.Codex, true, "synthetic", ProviderHealthCode.Current)],
                                aiGatewayNow),
                            renderOnly: true,
                            renderDpi: dpi,
                            activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
                        form.CreateControl();
                        using var bitmap = new Bitmap(
                            form.ClientSize.Width,
                            form.ClientSize.Height,
                            PixelFormat.Format32bppPArgb);
                        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                        var path = Path.GetFullPath(Path.Combine(
                            outputDirectory,
                            $"taskbar-mini-sub2api-{scenario.Name}-{locale}-{dpi}dpi.png"));
                        bitmap.Save(path, ImageFormat.Png);
                        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service={scenario.Name}");
                    }
                }
            }
        }
        RenderSub2ApiMiniScenarios();
        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
            {
                using var form = new BarForm(
                    new AppSettings
                    {
                        Locale = locale,
                        EnableAnimations = false,
                    },
                    new QuotaSnapshot(
                        [sub2ApiCard],
                        [new ProviderHealth(ProviderKind.Codex, false, "API service", ProviderHealthCode.Unavailable)],
                        aiGatewayNow),
                    renderOnly: true,
                    renderDpi: dpi,
                    activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
                form.CreateControl();
                using var bitmap = new Bitmap(
                    form.ClientSize.Width,
                    form.ClientSize.Height,
                    PixelFormat.Format32bppPArgb);
                form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                var path = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-sub2api-{locale}-{dpi}dpi.png"));
                bitmap.Save(path, ImageFormat.Png);
                Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service=sub2api availability=64 pool=4/12");
            }
        }

        var stackedSub2ApiSnapshot = new QuotaSnapshot(
            [
                new QuotaCard(
                    "codex.plus",
                    ProviderKind.Codex,
                    "Codex · 1",
                    "plus",
                    "#10a37f",
                    true,
                    [new QuotaWindow("7d", 31, aiGatewayNow.AddDays(4), TimeSpan.FromDays(7))]),
                sub2ApiCard,
            ],
            [new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current)],
            aiGatewayNow);
        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
            {
                using var form = new BarForm(
                    new AppSettings
                    {
                        Locale = locale,
                        EnableAnimations = false,
                    },
                    stackedSub2ApiSnapshot,
                    renderOnly: true,
                    renderDpi: dpi,
                    activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
                form.CreateControl();
                using var bitmap = new Bitmap(
                    form.ClientSize.Width,
                    form.ClientSize.Height,
                    PixelFormat.Format32bppPArgb);
                form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                var path = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-sub2api-stacked-{locale}-{dpi}dpi.png"));
                bitmap.Save(path, ImageFormat.Png);
                Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service=sub2api-stacked availability=64 pool=4/12");
            }
        }

        using (var sub2ApiLogo = LoadNativeAsset("ZGSTokenBar.App.Assets.openai-official-ios-icon.png"))
        using (var sub2ApiResetClock = LoadNativeAsset("ZGSTokenBar.App.Assets.fluent-clock-20-regular.png"))
        {
            var popoverScenarios = new[]
            {
                (Name: "complete", Card: sub2ApiCard),
                (Name: "partial", Card: partialSub2ApiCard),
                (Name: "known-none", Card: knownNoneSub2ApiCard),
                (Name: "unavailable", Card: unavailableSub2ApiCard),
                (Name: "legacy-complete", Card: legacySub2ApiCard),
                (Name: "generic-api", Card: genericApiCard),
            };
            foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
            {
                foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 144, 192 })
                {
                    foreach (var scenario in smoke ? popoverScenarios.Take(1) : popoverScenarios)
                    {
                        using var popover = new QuotaPopoverForm();
                        using var bitmap = popover.RenderForTest(
                            new QuotaPopoverContent(
                                scenario.Card,
                                scenario.Card.Windows.Single(),
                                null,
                                aiGatewayNow,
                                null,
                                false),
                            NativeText.For(locale),
                            sub2ApiLogo,
                            sub2ApiResetClock,
                            dpi,
                            aiGatewayNow);
                        var path = Path.GetFullPath(Path.Combine(
                            outputDirectory,
                            $"taskbar-mini-sub2api-popover-{scenario.Name}-{locale}-{dpi}dpi.png"));
                        bitmap.Save(path, ImageFormat.Png);
                        Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service={scenario.Name}");
                    }
                }
            }
        }

        var collapsedProvidersSnapshot = TaskbarMiniCaptureSnapshot(includeClaude: true);
        var allCollapsedProvidersSnapshot = new QuotaSnapshot(
            collapsedProvidersSnapshot.Cards.Append(aiGatewayCard).ToArray(),
            [
                new ProviderHealth(ProviderKind.Claude, true, "current", ProviderHealthCode.Current),
                new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current),
                new ProviderHealth(ProviderKind.AiGateway, true, "current", ProviderHealthCode.Current),
            ],
            aiGatewayNow);
        foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
        {
            var settings = new AppSettings
            {
                Locale = "zh-CN",
                UseTaskbarRings = true,
                EnableAnimations = false,
                MiniAreaLayouts = new(StringComparer.Ordinal)
                {
                    [MiniAreaIds.Claude] = new(true),
                    [MiniAreaIds.Codex] = new(true),
                    [MiniAreaIds.AiGateway] = new(true),
                    [MiniAreaIds.SystemMetrics] = new(true),
                },
            };
            using var form = new BarForm(
                settings,
                allCollapsedProvidersSnapshot,
                renderOnly: true,
                renderDpi: dpi,
                codexAccounts: codexAccounts,
                activeProviders: new HashSet<ProviderKind>
                {
                    ProviderKind.Claude,
                    ProviderKind.Codex,
                    ProviderKind.AiGateway,
                });
            form.SetSystemUsage(systemUsage);
            form.CreateControl();
            using var bitmap = new Bitmap(
                form.ClientSize.Width,
                form.ClientSize.Height,
                PixelFormat.Format32bppPArgb);
            form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var path = Path.GetFullPath(Path.Combine(
                outputDirectory,
                $"taskbar-mini-all-provider-cards-collapsed-zh-CN-{dpi}dpi.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} collapsed=all-provider-areas");
        }

        foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
        {
            var settings = new AppSettings
            {
                Locale = "zh-CN",
                UseTaskbarRings = true,
                EnableAnimations = false,
                MiniAreaLayouts = new(StringComparer.Ordinal)
                {
                    [MiniAreaIds.Claude] = new(true),
                    [MiniAreaIds.Codex] = new(false, 200),
                    [MiniAreaIds.SystemMetrics] = new(false, 120),
                },
            };
            using var form = new BarForm(
                settings,
                collapsedProvidersSnapshot,
                renderOnly: true,
                renderDpi: dpi,
                codexAccounts: codexAccounts);
            form.SetSystemUsage(systemUsage);
            form.CreateControl();
            using var bitmap = new Bitmap(
                form.ClientSize.Width,
                form.ClientSize.Height,
                PixelFormat.Format32bppPArgb);
            form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            var path = Path.GetFullPath(Path.Combine(
                outputDirectory,
                $"taskbar-mini-independent-area-layout-zh-CN-{dpi}dpi.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} claude=collapsed codex=200 system=120");
        }

        var pluginIcon = LoadNativeAssetBytes("ZGSTokenBar.App.Assets.deepseek-whale-icon.png");
        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 144, 192 })
            {
                foreach (var collapsed in smoke ? new[] { false } : new[] { false, true })
                {
                    var settings = new AppSettings
                    {
                        Locale = locale,
                        EnableAnimations = false,
                        MiniAreaLayouts = collapsed
                            ? new(StringComparer.Ordinal) { ["test.local-plugin"] = new(true) }
                            : new(StringComparer.Ordinal),
                    };
                    using var form = new BarForm(
                        settings,
                        new QuotaSnapshot([], [], aiGatewayNow),
                        renderOnly: true,
                        renderDpi: dpi,
                        activeProviders: new HashSet<ProviderKind>());
                    var text = new Dictionary<string, string>(StringComparer.Ordinal)
                    {
                        ["test.plugin.value"] = locale == "zh-CN" ? "可用余额" : "Available balance",
                    };
                    form.SetPluginMiniCards(
                    [
                        new PluginMiniCardView(
                            "test.local-plugin",
                            locale == "zh-CN" ? "本地插件" : "Local plugin",
                            new(
                                "card.test.local-plugin",
                                "test.local-plugin",
                                "test",
                                ContributionKind.Balance,
                                0,
                                "test.plugin.title",
                                "test.plugin.icon",
                                "accent.test",
                                [new("test.plugin.value", new("currency", Text: "CNY", Decimal: 42.36m))]),
                            text,
                            pluginIcon),
                    ]);
                    form.CreateControl();
                    using var bitmap = new Bitmap(
                        form.ClientSize.Width,
                        form.ClientSize.Height,
                        PixelFormat.Format32bppPArgb);
                    form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                    var collapseSuffix = collapsed ? "-collapsed" : string.Empty;
                    var path = Path.GetFullPath(Path.Combine(
                        outputDirectory,
                        $"taskbar-mini-plugin-{locale}{collapseSuffix}-{dpi}dpi.png"));
                    bitmap.Save(path, ImageFormat.Png);
                    Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} generic-plugin collapsed={collapsed}");
                }
            }
        }

        using (var aiGatewayLogo = LoadNativeAsset("ZGSTokenBar.App.Assets.deepseek-whale-icon.png"))
        using (var aiGatewayResetClock = LoadNativeAsset("ZGSTokenBar.App.Assets.fluent-clock-20-regular.png"))
        {
            foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
            {
                using var popover = new QuotaPopoverForm();
                using var bitmap = popover.RenderForTest(
                    new QuotaPopoverContent(
                        aiGatewayCard,
                        aiGatewayCard.Windows.Single(),
                        null,
                        aiGatewayNow,
                        null,
                        false,
                        aiGatewayUsage),
                    NativeText.For(locale),
                    aiGatewayLogo,
                    aiGatewayResetClock,
                    96,
                    aiGatewayNow);
                var path = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-ai-gateway-popover-{locale}-96dpi.png"));
                bitmap.Save(path, ImageFormat.Png);
                Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} service=ai-gateway-popover");
            }
        }

        var accountCard = TaskbarMiniCaptureSnapshot(false).Cards[0] with
        {
            AccountHint = "c***t@example.test",
        };
        var quotas = new[]
        {
            new CodexAccountQuota(
                "account-current",
                [
                    new QuotaWindow("5h", 12, DateTimeOffset.UtcNow.AddHours(2), TimeSpan.FromHours(5)),
                    new QuotaWindow("7d", 70, DateTimeOffset.UtcNow.AddDays(4), TimeSpan.FromDays(7)),
                ]),
            new CodexAccountQuota(
                "account-second",
                [new QuotaWindow("5h", 45, DateTimeOffset.UtcNow.AddHours(2), TimeSpan.FromHours(5))]),
            new CodexAccountQuota(
                "account-plus",
                [new QuotaWindow("7d", 2, DateTimeOffset.UtcNow.AddDays(4), TimeSpan.FromDays(7))]),
            new CodexAccountQuota(
                "account-plus-second",
                [new QuotaWindow("7d", 81, DateTimeOffset.UtcNow.AddDays(4), TimeSpan.FromDays(7))]),
            new CodexAccountQuota(
                "account-free",
                [new QuotaWindow("30d", 0, DateTimeOffset.UtcNow.AddDays(20), TimeSpan.FromDays(30))]),
        };
        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
            {
                using var accountPopover = new CodexAccountsPopoverForm();
                using var accountBitmap = accountPopover.RenderForTest(
                    codexAccounts,
                    accountCard,
                    NativeText.For(locale),
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
                    dpi,
                    quotas);
                var accountPath = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-codex-accounts-popover-{locale}-{dpi}dpi.png"));
                accountBitmap.Save(accountPath, ImageFormat.Png);
                Console.WriteLine($"{accountPath} {accountBitmap.Width}x{accountBitmap.Height}");
            }
        }

        foreach (var locale in smoke ? new[] { "zh-CN" } : new[] { "en", "zh-CN" })
        {
            var text = NativeText.For(locale);
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 192 })
            {
                using var hintPopover = new TaskbarHintPopoverForm();
                var detail = text.RefreshUpdatedDetail(TimeSpan.FromMinutes(1));
                using var hintBitmap = hintPopover.RenderForTest(
                    text.RefreshNow,
                    detail,
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
                    dpi);
                var hintPath = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-hint-popover-{locale}-{dpi}dpi.png"));
                hintBitmap.Save(hintPath, ImageFormat.Png);
                Console.WriteLine($"{hintPath} {hintBitmap.Width}x{hintBitmap.Height}");

                using var pluginPopover = new TaskbarHintPopoverForm();
                var pluginTitle = locale == "zh-CN" ? "本地插件" : "Local plugin";
                var pluginDetail = locale == "zh-CN"
                    ? "可用余额: ¥42.36\n缓存命中率: 83.1%"
                    : "Available balance: ¥42.36\nCache hit rate: 83.1%";
                using var pluginBitmap = pluginPopover.RenderForTest(
                    pluginTitle,
                    pluginDetail,
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
                    dpi);
                var pluginPath = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-plugin-popover-{locale}-{dpi}dpi.png"));
                pluginBitmap.Save(pluginPath, ImageFormat.Png);
                Console.WriteLine($"{pluginPath} {pluginBitmap.Width}x{pluginBitmap.Height}");
            }
        }

        var now = DateTimeOffset.Parse("2026-07-31T18:00:00+08:00");
        var card = new QuotaCard(
            "codex.1",
            ProviderKind.Codex,
            "Codex · 1",
            "pro",
            "#10a37f",
            true,
            [new QuotaWindow("7d", 29, now.AddDays(4), TimeSpan.FromDays(7))])
        {
            AccountHint = "c***t@example.test",
            CapturedAt = now,
        };
        var stablePace = new QuotaPaceEstimate(
            QuotaPaceStatus.ProjectedExhaustion,
            new QuotaCyclePace(
                21,
                8,
                .82,
                now.AddHours(86),
                false,
                .9),
            new QuotaRecentTrend(
                TimeSpan.FromHours(1),
                8.4,
                now.AddHours(8).AddMinutes(27),
                false,
                QuotaTrendConfidence.Stable),
            TimeSpan.FromHours(1),
            now.AddMinutes(15));
        var provisionalProjectedAt = now.AddHours((100 - 29) / 8d);
        var provisionalResetsFirst = provisionalProjectedAt >= card.Windows[0].ResetsAt;
        var provisionalPace = new QuotaPaceEstimate(
            provisionalResetsFirst
                ? QuotaPaceStatus.ResetsBeforeExhaustion
                : QuotaPaceStatus.ProjectedExhaustion,
            new QuotaCyclePace(40, -11, .6, now.AddDays(5), true, 1.4),
            new QuotaRecentTrend(
                TimeSpan.FromMinutes(15),
                8,
                provisionalProjectedAt,
                provisionalResetsFirst,
                QuotaTrendConfidence.Provisional),
            TimeSpan.FromMinutes(15),
            now.AddMinutes(15));
        var cyclePace = new QuotaPaceEstimate(
            QuotaPaceStatus.ProjectedExhaustion,
            new QuotaCyclePace(24, 5, 4, now.AddHours(17).AddMinutes(45), false, .8),
            ValidUntil: now.AddMinutes(15));
        var quietPace = new QuotaPaceEstimate(
            QuotaPaceStatus.NoMeaningfulConsumption,
            new QuotaCyclePace(29, 0, .8, now.AddHours(100), true, 1.1),
            ObservedSpan: TimeSpan.FromHours(1),
            ValidUntil: now.AddMinutes(15));
        var noResetCard = card with
        {
            Key = "codex.no-reset",
            Windows = [new QuotaWindow("7d", 29, null, TimeSpan.FromDays(7))],
        };
        var midCycleCard = card with
        {
            Key = "codex.mid-cycle",
            Windows = [new QuotaWindow("7d", 66, now.AddDays(4), TimeSpan.FromDays(7))],
        };
        var midCyclePace = new QuotaPaceTracker().Estimate(
            midCycleCard,
            midCycleCard.Windows[0],
            now,
            5);
        var blockedCard = new QuotaCard(
            "claude.blocked",
            ProviderKind.Claude,
            "Claude",
            "pro",
            "#d97757",
            true,
            [new QuotaWindow("5h", 29, now.AddHours(2), TimeSpan.FromHours(5))])
        {
            CapturedAt = now,
        };
        var scenarios = new (string Name, QuotaPopoverContent Content)[]
        {
            ("stable-over", new QuotaPopoverContent(card, card.Windows[0], null, now, stablePace, false)),
            ("pinned", new QuotaPopoverContent(card, card.Windows[0], null, now, stablePace, true)),
            ("reset-reserve", new QuotaPopoverContent(card, card.Windows[0], null, now,
                new QuotaPaceTracker().Estimate(card, card.Windows[0], now, 5), false)),
            ("provisional-reserve", new QuotaPopoverContent(card, card.Windows[0], null, now, provisionalPace, false)),
            ("cycle-fallback", new QuotaPopoverContent(card, card.Windows[0], null, now, cyclePace, false)),
            ("quiet", new QuotaPopoverContent(card, card.Windows[0], null, now, quietPace, false)),
            ("token-capacity", new QuotaPopoverContent(
                card,
                card.Windows[0],
                null,
                now,
                stablePace,
                false,
                null,
                new CodexQuotaTokenSummary(
                    card.Key,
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
                    RecentWeeklyAverageTokens: 5_000_000_000))),
            ("token-capacity-mid-cycle", new QuotaPopoverContent(
                midCycleCard,
                midCycleCard.Windows[0],
                null,
                now,
                midCyclePace,
                false,
                null,
                new CodexQuotaTokenSummary(
                    midCycleCard.Key,
                    "7d",
                    TimeSpan.FromDays(7).Ticks,
                    4_311_063_479,
                    null,
                    null,
                    0,
                    true,
                    1_638_204_122,
                    38,
                    false,
                    RecentWeeklyAverageTokens: 5_000_000_000))),
            ("token-local", new QuotaPopoverContent(
                midCycleCard, midCycleCard.Windows[0], null, now, midCyclePace, false,
                CodexQuotaTokens: new CodexQuotaTokenSummary(
                    midCycleCard.Key, "7d", TimeSpan.FromDays(7).Ticks, null, null, null, 0,
                    HasCurrentObservation: true, CurrentObservedTokens: 976_685_526,
                    CoversCycleStart: false, IsCurrentLocalFallback: true))),
            ("token-local-estimate", new QuotaPopoverContent(
                midCycleCard, midCycleCard.Windows[0], null, now, midCyclePace, false,
                CodexQuotaTokens: new CodexQuotaTokenSummary(
                    midCycleCard.Key, "7d", TimeSpan.FromDays(7).Ticks, 1_575_299_235, null, null, 0,
                    HasCurrentObservation: true, CurrentObservedTokens: 976_685_526,
                    CurrentObservedSpanPercent: 62, IsCurrentLocalFallback: true))),
            ("token-early-sample", new QuotaPopoverContent(
                midCycleCard, midCycleCard.Windows[0], null, now, midCyclePace, false,
                CodexQuotaTokens: new CodexQuotaTokenSummary(
                    midCycleCard.Key, "7d", TimeSpan.FromDays(7).Ticks, null, null, null, 0,
                    HasCurrentObservation: true, CurrentObservedTokens: 500_000,
                    CurrentObservedSpanPercent: .5))),
            ("no-reset", new QuotaPopoverContent(
                noResetCard,
                noResetCard.Windows[0],
                null,
                now,
                new QuotaPaceEstimate(QuotaPaceStatus.Learning),
                false)),
            ("weekly-blocked", new QuotaPopoverContent(
                blockedCard,
                blockedCard.Windows[0],
                now.AddDays(3),
                now,
                new QuotaPaceEstimate(QuotaPaceStatus.WeeklyBlocked),
                false)),
        };
        using var providerLogo = LoadNativeAsset(
            "ZGSTokenBar.App.Assets.openai-official-ios-icon.png");
        using var claudeLogo = LoadNativeAsset(
            "ZGSTokenBar.App.Assets.claude-icon-rounded.png");
        using var resetClockIcon = LoadNativeAsset(
            "ZGSTokenBar.App.Assets.fluent-clock-20-regular.png");
        foreach (var scenario in scenarios)
        {
            ValidateCapturePaceScenario(scenario.Content);
        }
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in smoke ? new[] { 192 } : new[] { 96, 144, 192 })
            {
                foreach (var scenario in smoke ? scenarios.Take(1) : scenarios)
                {
                    using var popover = new QuotaPopoverForm();
                    using var bitmap = popover.RenderForTest(
                        scenario.Content,
                        NativeText.For(locale),
                        scenario.Content.Card.Provider == ProviderKind.Claude
                            ? claudeLogo
                            : providerLogo,
                        resetClockIcon,
                        dpi,
                        now);
                    var suffix = scenario.Name == "stable-over" ? string.Empty : $"-{scenario.Name}";
                    var path = Path.GetFullPath(Path.Combine(
                        outputDirectory,
                        $"taskbar-mini-quota-popover-{locale}-{dpi}dpi{suffix}.png"));
                    bitmap.Save(path, ImageFormat.Png);
                    Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
                }

                var tokenUsage = new CodexTokenUsageSummary(
                    12_345_678,
                    172_600_000_000,
                    2_179,
                    now,
                    337_671_064,
                    332_691_712,
                    12_000_000,
                    11_400_000,
                    TodaySpend: new CodexSpendPeriod(
                        12_000_000,
                        11_400_000,
                        345_678,
                        0,
                        0,
                        12_345_678,
                        0,
                        11.48m),
                    Last30DaysSpend: new CodexSpendPeriod(
                        168_000_000_000,
                        164_000_000_000,
                        4_600_000_000,
                        0,
                        0,
                        172_500_000_000,
                        100_000_000,
                        152.73m));
                using var systemPopover = new SystemUsagePopoverForm();
                using var systemBitmap = systemPopover.RenderForTest(
                    new SystemUsagePopoverContent(systemUsage, false),
                    NativeText.For(locale),
                    QuotaBackgroundPalette.Resolve(AppSettings.DefaultBackgroundPalette),
                    dpi);
                var systemPath = Path.GetFullPath(Path.Combine(
                    outputDirectory,
                    $"taskbar-mini-system-usage-popover-{locale}-{dpi}dpi.png"));
                systemBitmap.Save(systemPath, ImageFormat.Png);
                Console.WriteLine($"{systemPath} {systemBitmap.Width}x{systemBitmap.Height}");
            }
        }
    }

    static void ValidateCapturePaceScenario(QuotaPopoverContent content)
    {
        if (content.Window.ResetsAt is not { } reset || content.Pace is not { } pace) return;

        if (pace.Recent is { ProjectedExhaustedAt: { } recentProjected } recent)
        {
            var resetsFirst = recentProjected >= reset;
            if (recent.ResetsBeforeExhaustion != resetsFirst)
            {
                throw new InvalidOperationException("capture recent trend contradicts its reset time");
            }

            var expectedStatus = resetsFirst
                ? QuotaPaceStatus.ResetsBeforeExhaustion
                : QuotaPaceStatus.ProjectedExhaustion;
            if (pace.Status != expectedStatus)
            {
                throw new InvalidOperationException("capture pace status contradicts its recent projection");
            }

            if (content.Window.UsedPercent is { } used && recent.PercentPerHour > 0)
            {
                var projectedFromRate = content.CapturedAt.AddHours((100 - used) / recent.PercentPerHour);
                if ((projectedFromRate - recentProjected).Duration() > TimeSpan.FromMinutes(1))
                {
                    throw new InvalidOperationException("capture recent rate contradicts its exhaustion time");
                }
            }
        }

        if (pace.Cycle is { ProjectedExhaustedAt: { } cycleProjected } cycle
            && cycle.ResetsBeforeExhaustion != (cycleProjected >= reset))
        {
            throw new InvalidOperationException("capture cycle pace contradicts its reset time");
        }
    }

    static Image LoadNativeAsset(string logicalName)
    {
        using var stream = typeof(BarForm).Assembly.GetManifestResourceStream(logicalName)
            ?? throw new InvalidOperationException($"Missing embedded asset: {logicalName}");
        using var image = Image.FromStream(stream);
        return new Bitmap(image);
    }

    static byte[] LoadNativeAssetBytes(string logicalName)
    {
        using var stream = typeof(BarForm).Assembly.GetManifestResourceStream(logicalName)
            ?? throw new InvalidOperationException($"Missing embedded asset: {logicalName}");
        using var buffer = new MemoryStream();
        stream.CopyTo(buffer);
        return buffer.ToArray();
    }

    static QuotaSnapshot FourCodexPoolSnapshot(DateTimeOffset now)
    {
        var weeklyUsed = new[] { 10d, 30d, 50d, 70d };
        var fiveHourUsed = new[] { 5d, 15d, 25d, 35d };
        var cards = Enumerable.Range(0, 4)
            .Select(index => new QuotaCard(
                $"codex.{index + 1}",
                ProviderKind.Codex,
                $"Codex · {index + 1}",
                "pro",
                "#10a37f",
                index == 0,
                [
                    new QuotaWindow(
                        "5h",
                        fiveHourUsed[index],
                        now.AddHours(4 - index),
                        TimeSpan.FromHours(5)),
                    new QuotaWindow(
                        "7d",
                        weeklyUsed[index],
                        now.AddDays(4 - index),
                        TimeSpan.FromDays(7)),
                ])
            {
                CapturedAt = now,
            })
            .ToArray();
        return new QuotaSnapshot(
            cards,
            [new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current)],
            now)
        {
            CodexAccounts = cards
                .Select((card, index) => new CodexAccountQuota(
                    $"pool-account-{index + 1}",
                    card.Windows,
                    now)
                {
                    CardKey = card.Key,
                })
                .ToArray(),
        };
    }

    static QuotaSnapshot TaskbarMiniCaptureSnapshot(bool includeClaude, int codexCount = 2)
    {
        var now = DateTimeOffset.UtcNow;
        var cards = new List<QuotaCard>();
        if (includeClaude)
        {
            cards.Add(new QuotaCard(
                "claude",
                ProviderKind.Claude,
                "Claude",
                "pro",
                "#d97757",
                true,
                [
                    new QuotaWindow("5h", 29, now.AddHours(3), TimeSpan.FromHours(5)),
                    new QuotaWindow("1w", 30, now.AddDays(5), TimeSpan.FromDays(7)),
                    new QuotaWindow("Fable", 48, now.AddDays(5), TimeSpan.FromDays(7)),
                ]));
        }

        cards.Add(new QuotaCard(
            "codex.1",
            ProviderKind.Codex,
            "Codex · 1",
            "pro",
            "#10a37f",
            true,
            [new QuotaWindow("7d", 7, now.AddDays(4), TimeSpan.FromDays(7))]));
        cards.Add(new QuotaCard(
            "codex.2",
            ProviderKind.Codex,
            "Codex · 2",
            "pro",
            "#10a37f",
            false,
            [
                new QuotaWindow("5h", 12, now.AddHours(2), TimeSpan.FromHours(5)),
                new QuotaWindow("7d", 100, now.AddDays(2), TimeSpan.FromDays(7)),
            ]));
        if (codexCount >= 3)
        {
            cards.Add(new QuotaCard(
                "codex.3",
                ProviderKind.Codex,
                "Codex · 3",
                "plus",
                "#10a37f",
                false,
                [new QuotaWindow("7d", 24, now.AddDays(6), TimeSpan.FromDays(7))]));
        }
        if (codexCount >= 4)
        {
            cards.Add(new QuotaCard(
                "codex.4",
                ProviderKind.Codex,
                "Codex · 4",
                "plus",
                "#10a37f",
                false,
                [new QuotaWindow("7d", 48, now.AddDays(3), TimeSpan.FromDays(7))]));
        }
        return new QuotaSnapshot(
            cards,
            [
                new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current),
            ],
            now);
    }
}
