using System.Drawing;
using System.Reflection;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

internal static class GlassDockOverflowTests
{
    internal static void Run(string? captures = null)
    {
        ActiveAccountsAndIdleGrok(captures);
        var used = Ring("used", 80);
        var zero = Ring("zero", 100) with { OverflowOnly = true };
        var idle = Ring("idle", 70) with { OverflowOnly = true };
        var exhausted = Ring("exhausted", 0);
        var unknown = Ring("unknown", null) with { Warn = true };
        GlassDockRing[] rings = [zero, used, idle, exhausted, unknown];
        var plan = GlassDockLayout.Plan(rings, maxVisible: 8);
        Check(plan.Visible.SequenceEqual([exhausted, unknown, used]) && plan.OverflowCount == 2,
            "Unused accounts remain in overflow even when primary slots are available");
        var expanded = GlassDockLayout.PlanExpanded(rings, maxVisible: 8);
        Check(expanded.Visible.Take(plan.Visible.Count).SequenceEqual(plan.Visible)
            && expanded.Visible.Count == rings.Length, "Expanding retains primary positions and reveals every unused account");
        var onlyIdle = GlassDockLayout.Plan([zero, idle]);
        Check(onlyIdle.Visible.Count == 0 && onlyIdle.OverflowCount == 2 && onlyIdle.Slots is [{ Chip: true } chip]
            && chip.Bounds.Left >= GlassDockLayout.PadLeft && chip.Bounds.Right < onlyIdle.RouterBounds.Left,
            "An all-unused set still has a visible non-overlapping +N entry");
        Check(GlassDockLayout.Plan(rings, maxVisible: 1).OverflowUrgent,
            "An unknown authenticated account in overflow keeps an attention indicator");
        UrgentChipIsDistinct(captures);
        var activeCodex = Ring("active Codex", 99) with { InUse = true };
        Check(GlassDockLayout.Plan([exhausted, activeCodex], maxVisible: 1).Visible.SequenceEqual([activeCodex]),
            "A running account wins a primary slot over an idle low-quota reading.");
        GlassDockRing[] crowded =
        [
            Ring("used", 85) with { StableId = "codex-85", ProviderOrder = 10, AccountOrder = 0 },
            Ring("low", 11) with { StableId = "codex-11", ProviderOrder = 10, AccountOrder = 1 },
            Ring("zero-active", 0) with { StableId = "codex-0", ProviderOrder = 10, AccountOrder = 2 },
            new("grok", "Grok", "grok", 0, 74, null, null, "#38bdf8") { StableId = "grok", ProviderOrder = 900, AccountOrder = 3 },
            Ring("idle", 90) with { StableId = "codex-idle", OverflowOnly = true, ProviderOrder = 10, AccountOrder = 4 },
        ];
        var crowdedPlan = GlassDockLayout.Plan(crowded, maxVisible: 3);
        Check(crowdedPlan.Visible.Select(r => r.StableId).SequenceEqual(["codex-85", "codex-11", "grok"])
            && crowdedPlan.OverflowCount == 2 && crowdedPlan.OverflowUrgent,
            "When active rings exceed capacity, active 0% Codex yields to usable active providers and flags +N urgent");

        var now = DateTimeOffset.UtcNow;
        var cards = new[] { Card("used", 20), Card("zero", 0, active: false), Card("idle", 30, active: false),
            Card("exhausted", 100), Card("unknown", null), Card("signed-out", null, active: false, known: false) };
        foreach (var dpi in new[] { 96, 192 })
        {
            using var bar = new BarForm(new AppSettings { EnableAnimations = false },
                new QuotaSnapshot(cards, [new(ProviderKind.Codex, true, "fixture", ProviderHealthCode.Current)], now),
                renderOnly: true, renderDpi: dpi, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
            Paint("collapsed");
            var width = bar.Width;
            Check(bar.VisibleCodexAccountCount == 3 && bar.DockVisibilityEntries().Count == 5,
                "The native dock keeps exhausted/unknown accounts visible and never invents a signed-out account");
            bar.SetGlassExpandedForAcceptance(true); Paint("expanded");
            Check(bar.VisibleCodexAccountCount == 5 && bar.Width > width,
                "Explicit expansion paints both zero-usage and inactive authenticated accounts");
            bar.SetGlassExpandedForAcceptance(false); Paint("reclosed");
            Check(bar.Width == width && bar.VisibleCodexAccountCount == 3,
                "Collapsing restores the compact account selection and width");

            bar.SetDockBlockOrder([GlassDockBlockIds.Rate, GlassDockBlockIds.Accounts]);
            Paint("moved-blocks");
            var blocks = bar.GetDockBlockStates();
            Check(blocks.Select(block => block.BlockId).SequenceEqual(["rate", "accounts", "system"])
                && bar.Width == width && bar.VisibleCodexAccountCount == 3,
                "The native dock paints the saved block order while keeping the same account selection and width");
            var accountBlock = blocks[1].Bounds;
            using (var menu = new System.Windows.Forms.ContextMenuStrip())
            {
                (string Id, string? Before)? move = null;
                bar.DockBlockMoveRequested += (id, before) => move = (id, before);
                bar.AddDockBlockMoveItems(menu, new PointF(accountBlock.X + 4, accountBlock.Y + 12));
                Check(menu.Items.Count == 3, "A middle dock block exposes both move directions");
                menu.Items[0].PerformClick();
                Check(move is ("accounts", "rate"), "Left move from the drawn account block targets the preceding rate block");
                menu.Items[1].PerformClick();
                Check(move is ("accounts", null), "Right move from the drawn account block moves it after the last visible block");
            }
            var chipPoint = new PointF(accountBlock.X + accountBlock.Width - GlassDockLayout.ChipWidth / 2f, GlassDockLayout.Height / 2f);
            Mouse("OnMouseDown", chipPoint);
            Mouse("OnMouseClick", chipPoint);
            Mouse("OnMouseUp", chipPoint);
            Paint("moved-blocks-expanded");
            Check(bar.VisibleCodexAccountCount == 5 && bar.GetDockBlockStates()[0].Bounds == blocks[0].Bounds,
                "The moved overflow chip expands the accounts while the rate block before it stays anchored");
            bar.SetGlassExpandedForAcceptance(false);
            Paint("moved-blocks-reclosed");

            var moves = new List<(string Id, string? Before)>();
            bar.DockBlockMoveRequested += (id, before) => moves.Add((id, before));
            var rate = blocks[0].Bounds;
            var rateGrip = new PointF(rate.X + rate.Width / 4f, chipPoint.Y);

            Mouse("OnMouseDown", chipPoint);
            Mouse("OnMouseMove", rateGrip);
            Check(moves.Count == 0, "A held block drag does not save its order before release");
            Mouse("OnMouseClick", rateGrip);
            Mouse("OnMouseUp", rateGrip);
            Check(moves.SequenceEqual([("accounts", "rate")]) && bar.Width == width,
                "Dragging the account overflow chip moves its entire block before the rate");

            Mouse("OnMouseDown", rateGrip);
            Mouse("OnMouseMove", chipPoint);
            Mouse("OnMouseClick", chipPoint);
            Mouse("OnMouseUp", chipPoint);
            Check(moves.SequenceEqual([("accounts", "rate"), ("rate", "system")])
                && bar.Width == width && bar.VisibleCodexAccountCount == 3,
                "Dropping over +N reorders the rate without activating overflow");

            Mouse("OnMouseDown", chipPoint);
            Mouse("OnMouseMove", rateGrip);
            var outside = new PointF(rateGrip.X, -5);
            Mouse("OnMouseMove", outside);
            Mouse("OnMouseUp", outside);
            Check(moves.Count == 2 && bar.Width == width, "Releasing outside the dock cancels the move");

            Mouse("OnMouseDown", chipPoint);
            Mouse("OnMouseMove", rateGrip);
            bar.Capture = false;
            Mouse("OnMouseUp", rateGrip);
            Check(moves.Count == 2, "Capture loss cancels a held block move");

            bar.SetDockBlockOrder(null);

            bar.SetHiddenDockItems(["card:zero"]);
            bar.SetGlassExpandedForAcceptance(true); Paint("manual-hidden");
            Check(bar.VisibleCodexAccountCount == 4 && !bar.DockVisibilityEntries().Single(item => item.Id == "card:zero").Visible,
                "Manual hiding remains authoritative even inside the expanded account set");

            void Mouse(string method, PointF point)
            {
                var scale = dpi / 96f;
                var args = new MouseEventArgs(MouseButtons.Left, 1,
                    (int)Math.Round(point.X * scale), (int)Math.Round(point.Y * scale), 0);
                typeof(BarForm).GetMethod(method, BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(bar, [args]);
            }

            void Paint(string state)
            {
                using var bitmap = new Bitmap(bar.Width, bar.Height);
                bar.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
                if (captures is null) return;
                Directory.CreateDirectory(captures);
                bitmap.Save(Path.Combine(captures, $"dock-overflow-{state}-{dpi}.png"));
            }
        }

        static GlassDockRing Ring(string label, double? remaining) => new("codex", "Codex", label, 0,
            remaining, null, null, "#10a37f");
        QuotaCard Card(string key, double? usedPercent, bool active = true, bool known = true) =>
            new(key, ProviderKind.Codex, "Codex · " + key, "pro", "#10a37f", active,
                [new("7d", usedPercent, now.AddDays(3), TimeSpan.FromDays(7))]) { HasAccountIdentity = known };
    }

    private static void Check(bool value, string message)
    { if (!value) throw new InvalidOperationException(message); }

    private static void UrgentChipIsDistinct(string? captures)
    {
        var shown = new GlassDockRing("a", "A", "a", 1, 80, null, null, "#10a37f") { StableId = "a" };
        var calm = GlassDockLayout.Plan([shown, shown with { StableId = "z", RemainingPercent = 80 }], maxVisible: 1);
        var urgent = GlassDockLayout.Plan([shown, shown with { StableId = "z", RemainingPercent = 5 }], maxVisible: 1);
        Check(!calm.OverflowUrgent && urgent.OverflowUrgent && calm.OverflowCount == 1 && urgent.OverflowCount == 1
            && calm.Slots.Single(slot => slot.Chip).Bounds == urgent.Slots.Single(slot => slot.Chip).Bounds,
            "only a hidden low quota turns the same +N chip urgent");
        var calmRed = RedPixels(Paint(calm, captures, "calm"));
        var urgentRed = RedPixels(Paint(urgent, captures, "urgent"));
        Check(urgentRed > calmRed + 12, "the urgent +N chip uses the low-quota red");

        static Bitmap Paint(GlassDockPlan plan, string? directory, string name)
        {
            var image = new Bitmap(plan.Width, plan.Height);
            using var graphics = Graphics.FromImage(image);
            graphics.Clear(Color.Black);
            using var badge = new Font("Segoe UI", 8f, FontStyle.Bold, GraphicsUnit.Pixel);
            GlassDockPainter.Draw(graphics, new GlassDockScene(
                false, plan.Width, 1f, plan, [], false, false, null, false,
                12, 86, 64, 8, false, 390.9, false, false), badge);
            if (directory is not null)
            {
                Directory.CreateDirectory(directory);
                image.Save(Path.Combine(directory, $"overflow-chip-{name}.png"));
            }

            return image;
        }

        static int RedPixels(Bitmap image)
        {
            using (image)
            {
                var count = 0;
                for (var y = 0; y < image.Height; y++)
                for (var x = 0; x < image.Width; x++)
                {
                    var pixel = image.GetPixel(x, y);
                    if (pixel.R > pixel.G + 30 && pixel.R > pixel.B + 20 && pixel.R > 100) count++;
                }

                return count;
            }
        }
    }

    private static void ActiveAccountsAndIdleGrok(string? captures)
    {
        var now = DateTimeOffset.UtcNow;
        foreach (var dpi in new[] { 96, 192 })
        {
            QuotaCard Card(string key, double used) => new(key, ProviderKind.Codex, "Codex · " + key, "pro", "#10a37f", true,
                [new("7d", used, now.AddDays(3), TimeSpan.FromDays(7))]) { HasAccountIdentity = true };
            using var bar = new BarForm(new AppSettings { EnableAnimations = false },
                new QuotaSnapshot([Card("1", 0), Card("2", 78)], [new(ProviderKind.Codex, true, "fixture", ProviderHealthCode.Current)], now),
                renderOnly: true, renderDpi: dpi, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
            var account = new UsageAccountSnapshot("fixture", "Grok", "paid", "grok-auth",
                [new("credits", "Monthly", 100, now.AddDays(20), TimeSpan.FromDays(30))], null, null, [], UsageFreshness.Current, now, null);
            var provider = new UsageProviderSnapshot(UsageProviderIds.Grok, "Grok", "#38bdf8", 900, [account]);
            bar.SetUsageBoard(new([provider]));
            bar.SetPluginMiniCards([new(UsageProviderIds.Grok, "Grok", UsageProjection.MiniCard(provider, true), new Dictionary<string, string>())]);
            bar.SetUsageProviderActivity(UsageProviderIds.Grok, false); Paint("idle-grok");
            Check(bar.VisibleCodexAccountCount == 2 && Plan().Visible.All(ring => ring.ProviderId != UsageProviderIds.Grok)
                && Plan().OverflowCount == 1, "Active Codex accounts survive a zero quota reading while idle Grok remains in overflow.");
            bar.SetUsageProviderActivity(UsageProviderIds.Grok, true); Paint("active-grok");
            Check(Plan().Visible.Any(ring => ring.ProviderId == UsageProviderIds.Grok), "Launching Grok promotes its signed-in account again.");
            bar.SetUsageProviderActivity(UsageProviderIds.Grok, null); Paint("unknown-activity");
            Check(Plan().Visible.Any(ring => ring.ProviderId == UsageProviderIds.Grok), "An unavailable process observation cannot hide an account as idle.");
            GlassDockPlan Plan() => (GlassDockPlan)typeof(BarForm).GetMethod("CurrentGlassPlan",
                System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.Invoke(bar, null)!;
            void Paint(string state)
            {
                using var image = new Bitmap(bar.Width, bar.Height); bar.DrawToBitmap(image, new Rectangle(Point.Empty, image.Size));
                if (captures is null) return;
                Directory.CreateDirectory(captures); image.Save(Path.Combine(captures, $"dock-priority-{state}-{dpi}.png"));
            }
        }
    }
}
